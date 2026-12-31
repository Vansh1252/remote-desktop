//! One viewer's WebRTC session: answer the offer, then stream until it ends.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use rtc::interceptor::{Registry, Slot};
use rtc::peer_connection::configuration::media_engine::MIME_TYPE_H264;
use rtc::peer_connection::configuration::setting_engine::{SctpMaxMessageSize, SettingEngineBuilder};
use rtc::rtcp::receiver_report::ReceiverReport;
use rtc::rtp::packetizer::Packetizer;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use serde_json::Value;
use tokio::sync::mpsc as tmpsc;
use webrtc::data_channel::DataChannel;
use webrtc::media_stream::MediaStreamTrack;
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::peer_connection::{
    MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder,
    RTCIceGatheringState, RTCIceServer, RTCPeerConnectionState, RTCSessionDescription, register_default_interceptors,
};
use webrtc::rtp_transceiver::RtpSender;

use crate::auth::Credential;
use crate::channel::{channel_task, poll_host};
use crate::feedback::ViewerFeedback;
use crate::state::{Guard, Live, Shared};
use crate::{
    ApprovalRequest, CONNECT_TIMEOUT, DC_SEND_LIMIT, FEEDBACK_SLOT, FRAME_QUEUE, GATHER_TIMEOUT, HostEvent, RTP_MTU,
    Res, capture,
};

/// The browser's `RTCIceServer[]` JSON (`urls` is a string or an array) as webrtc-rs servers.
/// Entries webrtc-rs would reject (bad URL, TURN without credentials) are dropped: one bad entry
/// would otherwise fail the whole PeerConnection.
pub(crate) fn ice_servers(v: &Value) -> Vec<RTCIceServer> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let urls = match &s["urls"] {
                Value::String(u) => vec![u.clone()],
                Value::Array(a) => a.iter().filter_map(|u| u.as_str().map(str::to_owned)).collect(),
                _ => return None,
            };
            let server = RTCIceServer { urls, username: text(&s["username"]), credential: text(&s["credential"]) };
            (!server.urls.is_empty() && server.urls().is_ok()).then_some(server)
        })
        .collect()
}

pub(crate) struct Handler {
    pub(crate) gathered: tmpsc::Sender<()>,
    /// true = connected, false = this session is over (connection failed/closed, data channel closed).
    pub(crate) up: tmpsc::Sender<bool>,
    pub(crate) sh: Arc<Shared>,
    pub(crate) live: Arc<Live>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.gathered.try_send(());
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        log::info!("connection: {state}");
        // Not Disconnected: that is often a short network blip ICE recovers from (back to
        // Connected); if it doesn't, webrtc-rs moves on to Failed by itself.
        match state {
            RTCPeerConnectionState::Connected => _ = self.up.try_send(true),
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => _ = self.up.try_send(false),
            _ => {}
        }
    }

    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        tokio::spawn(channel_task(dc, self.sh.clone(), self.live.clone(), self.up.clone()));
    }
}

/// Answers one viewer offer and starts streaming once connected. Returns the answer JSON.
/// ponytail: one viewer at a time, a newly connected one replaces the previous one; multi-viewer needs a session map.
/// `ice` is empty on the LAN, else the STUN/TURN servers the connection server handed out.
/// `resumed` is the resume token the offer was accepted with, if any; `code`, the session code, if it was that;
/// `cred`, the credential behind it otherwise (when that stops holding, the session ends).
pub(crate) async fn answer(
    sh: Arc<Shared>,
    offer: &str,
    viewer: ApprovalRequest,
    resumed: Option<String>,
    code: Option<String>,
    cred: Option<Credential>,
    ice: Vec<RTCIceServer>,
) -> Res<RTCSessionDescription> {
    let offer: RTCSessionDescription = serde_json::from_str(offer)?;

    let codec = RTCRtpCodec {
        mime_type: MIME_TYPE_H264.to_owned(),
        clock_rate: 90000,
        channels: 0,
        sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".to_owned(),
        // No goog-remb: the browser's estimate is meaningless without abs-send-time (§3.15).
        rtcp_feedback: vec![],
    };
    let mut media = MediaEngine::default();
    media.register_codec(RTCRtpCodecParameters { rtp_codec: codec.clone(), payload_type: 102 }, RtpCodecKind::Video)?;
    // The defaults negotiate `nack pli` on our codec, so the viewer does send PLIs.
    let registry = register_default_interceptors(Registry::new(), &mut media)?
        .with(Slot::from(FEEDBACK_SLOT), ViewerFeedback::default());

    let epoch = sh.epoch.load(Ordering::SeqCst);
    let live =
        Arc::new(Live { resumed_with: resumed, code, cred, epoch, ..Live::new(viewer, capture::primary_index()) });
    let (gathered, mut gathered_rx) = tmpsc::channel(1);
    let (up, up_rx) = tmpsc::channel(4);
    let handler = Handler { gathered, up, sh: sh.clone(), live: live.clone() };

    // 256 KB data channel messages (default 64 KB) so clipboard text fits in one `clip`.
    let pc = PeerConnectionBuilder::new()
        .with_configuration(RTCConfigurationBuilder::new().with_ice_servers(ice).build())
        .with_setting_engine(
            SettingEngineBuilder::new().with_sctp_max_message_size(SctpMaxMessageSize::Unbounded).build(),
        )
        .with_data_channel_send_buffer_limit(DC_SEND_LIMIT)
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .with_handler(Arc::new(handler))
        .with_udp_addrs(vec!["0.0.0.0:0"])
        .build()
        .await?;

    let ssrc = rand::random::<u32>();
    // Our own packetizer rather than TrackLocalStaticSample's: that one stamps each frame with the
    // sum of the *earlier* frames' durations, i.e. the previous frame's time. DXGI sends frames only
    // when the screen changes, so the gaps are uneven, and an off-by-one-frame timestamp looks like
    // network jitter: the viewer's jitter buffer (and latency) keeps growing. stream_session stamps
    // each frame with its own time instead.
    let packetizer = rtc::rtp::packetizer::new_packetizer(
        Instant::now(),
        RTP_MTU,
        0, // set per packet: the negotiated payload type
        ssrc,
        codec.payloader()?,
        Box::new(rtc::rtp::sequence::new_random_sequencer()),
        codec.clock_rate,
    );
    let track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
        "screen".into(),
        "screen-video".into(),
        "screen".into(),
        RtpCodecKind::Video,
        vec![RTCRtpEncodingParameters {
            rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(ssrc), ..Default::default() },
            codec,
            ..Default::default()
        }],
    )));
    let sender = pc.add_track(track.clone() as Arc<dyn TrackLocal>).await?;

    pc.set_remote_description(offer).await?;
    let ans = pc.create_answer(None).await?;
    pc.set_local_description(ans).await?;
    // Non-trickle: the answer carries every candidate gathered by now (local_description fills
    // them in), so a slow or dead STUN/TURN server costs at most GATHER_TIMEOUT.
    _ = tokio::time::timeout(GATHER_TIMEOUT, gathered_rx.recv()).await;
    let local = pc.local_description().await.ok_or("no local description")?;

    tokio::spawn(stream_session(sh, live, pc, track, packetizer, sender, up_rx));
    Ok(local)
}

/// The session behind one answer: once the viewer connects, it replaces the current one and
/// streams until the viewer leaves, the host user disconnects it, or a newer viewer replaces it.
pub(crate) async fn stream_session(
    sh: Arc<Shared>,
    live: Arc<Live>,
    pc: impl PeerConnection,
    track: Arc<TrackLocalStaticRTP>,
    mut packetizer: impl Packetizer,
    sender: Arc<dyn RtpSender>,
    mut up: tmpsc::Receiver<bool>,
) {
    tokio::select! {
        u = up.recv() => if u != Some(true) { _ = pc.close().await; return; },
        _ = sh.kick.notified() => { _ = pc.close().await; return; }
        _ = tokio::time::sleep(CONNECT_TIMEOUT) => { _ = pc.close().await; return; }
    }
    // The select above only hears kicks from the moment it runs; `admit` also knows of those while the offer was answered.
    if !sh.admit(&live) {
        _ = pc.close().await;
        return;
    }
    // Connected: only now replace the current viewer, so a newcomer whose ICE fails leaves a working
    // session alone. No .await until `kicked` is enabled: a Disconnect click must reach either the
    // replaced session or this one, never fall in between.
    sh.kick.notify_waiters();
    let kicked = sh.kick.notified();
    tokio::pin!(kicked);
    kicked.as_mut().enable();
    if sh.epoch.load(Ordering::SeqCst) != live.epoch + 1 {
        _ = pc.close().await; // kicked between `admit` and `enable`
        return;
    }
    *sh.session.lock().unwrap() = Some(live.clone());
    sh.resumes.lock().unwrap().add(&live.resume, live.cred.clone());
    // A session code lets one viewer in, then it's spent: a code seen over someone's shoulder, or
    // left in a chat, is no good later. (Before Connected, which makes the UI show the new one.)
    if live.code.is_some() {
        sh.new_code();
    }
    let guard = Guard(sh.clone(), live.clone());
    sh.emit(HostEvent::Connected { name: live.name.clone(), ip: live.ip.clone(), via: live.via });

    let pt = match sender
        .get_parameters()
        .await
        .ok()
        .and_then(|p| p.rtp_parameters.codecs.first().map(|c| c.payload_type))
    {
        Some(pt) => pt,
        None => {
            log::error!("no negotiated H.264 codec");
            _ = pc.close().await;
            return;
        }
    };
    // Capture runs on its own thread; frames come back over a channel (blocking_send errors
    // instead of panicking once this task is gone).
    let (frame_tx, mut frames) = tmpsc::channel::<(Vec<u8>, Instant)>(FRAME_QUEUE);
    let start = Instant::now();
    let l = live.clone();
    std::thread::spawn(move || {
        let res = capture::stream(&l.stop, &l.monitor, &l.quality, &l.rect, &l.want_idr, &l.net_bps, |data, at| {
            _ = frame_tx.blocking_send((data, at))
        });
        if let Err(e) = res {
            log::error!("capture stopped: {e}");
        }
    });
    let (s, l) = (sh.clone(), live.clone());
    std::thread::spawn(move || poll_host(&s, &l));
    // ViewerFeedback lets through keyframe requests and what bandwidth adaptation needs.
    let (t, l) = (track.clone(), live.clone());
    let feedback = tokio::spawn(async move {
        let mut bwe = capture::Bwe::default();
        let mut saw_rr = false; // logged once: is the viewer's feedback arriving?
        while let Some(TrackLocalEvent::OnRtcpPacket(packets)) = t.poll().await {
            let cap = capture::QUALITIES[l.quality.load(Ordering::Relaxed).min(capture::QUALITIES.len() - 1)].1;
            let before = l.net_bps.load(Ordering::Relaxed);
            let mut bps = None;
            for p in &packets {
                let p = p.as_any();
                if let Some(rr) = p.downcast_ref::<ReceiverReport>() {
                    // We send one stream, so every report block is about it.
                    for r in &rr.reports {
                        if !saw_rr {
                            saw_rr = true;
                            log::info!(
                                "bandwidth: viewer sends receiver reports, loss {}%",
                                u32::from(r.fraction_lost) * 100 / 256
                            );
                        }
                        bps = Some(bwe.on_loss(f64::from(r.fraction_lost) / 256.0, cap));
                    }
                } else {
                    l.want_idr.store(true, Ordering::Relaxed); // PLI or FIR
                }
            }
            if let Some(bps) = bps {
                if u64::from(bps) * 10 < u64::from(before.min(cap)) * 9 {
                    log::info!("bandwidth: down to {} kbps", bps / 1000);
                }
                l.net_bps.store(bps, Ordering::Relaxed);
            }
        }
    });

    let was_kicked = loop {
        tokio::select! {
            f = frames.recv() => match f {
                Some((data, at)) => {
                    // RTP time = when the frame was encoded, on the 90 kHz video clock (wraps, as RTP does).
                    let ticks = (at.saturating_duration_since(start).as_secs_f64() * 90_000.0) as u64 as u32;
                    let pkts = packetizer.packetize(at, &data.into(), 0).unwrap_or_else(|e| {
                        log::warn!("packetize: {e}");
                        vec![]
                    });
                    for mut p in pkts {
                        p.header.payload_type = pt;
                        p.header.timestamp = p.header.timestamp.wrapping_add(ticks);
                        if let Err(e) = track.write_rtp(p).await {
                            log::warn!("write_rtp: {e}");
                            break;
                        }
                    }
                }
                None => break false, // capture thread ended
            },
            u = up.recv() => if u != Some(true) { break false }, // true again = recovered from a blip
            _ = &mut kicked => break true,
        }
    };
    feedback.abort();
    if was_kicked {
        // Replaced or disconnected by the host user: this viewer must not come back on its own.
        sh.resumes.lock().unwrap().revoke(&live.resume);
    }
    _ = pc.close().await;
    drop(guard);
}
