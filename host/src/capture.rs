use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use openh264::OpenH264API;
use openh264::encoder::{BitRate, Complexity, Encoder, EncoderConfig, FrameRate, Profile, RateControlMode, UsageType};
use openh264_sys2::{ENCODER_OPTION_BITRATE, SBitrateInfo, SPATIAL_LAYER_ALL};
use openh264::formats::{RgbaSliceU8, YUVBuffer};
use serde::Serialize;
use xcap::{FrameBufferPool, Monitor};

use crate::input::Rect;

/// Timed IDR on top of the ones the viewer asks for (`want_idr`): a decoder that lost a frame
/// without asking still recovers within this.
const KEYFRAME_EVERY: Duration = Duration::from_secs(2);
/// RGBA frame buffers cycling between xcap and the encoder: the recorder's queue (1), the one being
/// captured and the one being encoded.
const FRAME_BUFFERS: usize = 3;
/// How often to check `stop` and the switches while the screen is static.
const FRAME_WAIT: Duration = Duration::from_millis(100);
/// How often `stream` logs where each frame's time goes (docs/ARCHITECTURE.md §3.14 says how to read them).
const STATS_EVERY: Duration = Duration::from_secs(10);

/// Per-stage time over one STATS_EVERY window. `send` is time blocked handing the frame to the
/// network task: nonzero means the 8-frame queue is full, i.e. the network side can't keep up.
#[derive(Default)]
/// `rate` is the encoder's target at the end of the window (bandwidth adaptation, §3.15).
struct Timing { frames: u32, idr: u32, bytes: usize, convert: Duration, encode: Duration, encode_max: Duration, send: Duration, rate: u32 }

impl Timing {
    fn log(&self, secs: f32) {
        let ms = |d: Duration| d.as_secs_f32() * 1000.0 / self.frames.max(1) as f32;
        log::info!(
            "video: {:.1} fps | rgba->yuv {:.1} ms | encode {:.1} ms (max {:.0}) | send wait {:.1} ms | {} kbps of {} target | {} IDR",
            self.frames as f32 / secs, ms(self.convert), ms(self.encode), self.encode_max.as_secs_f32() * 1000.0,
            ms(self.send), (self.bytes as f32 * 8.0 / secs / 1000.0) as u32, self.rate / 1000, self.idr,
        );
    }
}

/// `(name, bits/s, fps)` per PROTOCOL §3 `quality`. Index 1 (balanced) is the default.
pub const QUALITIES: [(&str, u32, u32); 3] = [("quality", 12_000_000, 30), ("balanced", 6_000_000, 30), ("speed", 2_500_000, 20)];
pub const DEFAULT_QUALITY: usize = 1;
/// The lowest bitrate bandwidth adaptation goes to: below this a 1080p desktop is unreadable anyway.
pub const MIN_BPS: u32 = 300_000;

/// How fast the network lets us send, after the sender side of Google Congestion Control
/// (draft-ietf-rmcat-gcc §5–6), from what the viewer's browser reports about once a second.
/// docs/ARCHITECTURE.md §3.15 says why it is built this way.
/// ponytail: no pacing or probing, so a 2 s IDR burst on a jittery link can cost a backoff that takes
/// ~20 s to climb back; add a pacer that spreads each frame over its interval if that bites.
pub struct Bwe {
    est: f64,
    remb: f64,
}

impl Default for Bwe {
    fn default() -> Self {
        Self { est: f64::from(QUALITIES[0].1), remb: 0.0 }
    }
}

impl Bwe {
    /// An RTCP receiver report: `lost` is the fraction of packets lost since the previous one.
    /// Over 10% backs off in proportion; under 2% climbs 8% a report (~20 s from 1 to 6 Mbps).
    pub fn on_loss(&mut self, lost: f64, cap: u32) -> u32 {
        if lost > 0.10 {
            self.est *= 1.0 - 0.5 * lost;
        } else if lost < 0.02 {
            self.est *= 1.08;
        }
        self.clamp(cap)
    }

    /// A REMB, the browser's delay-based estimate. Only a *falling* one counts: that is the
    /// browser seeing queues build. A rising one only says the link isn't full, and a quiet
    /// screen sends little, so following it would cap a busy screen at what a quiet one needed.
    pub fn on_remb(&mut self, bps: f64, cap: u32) -> u32 {
        if bps < self.remb {
            self.est = self.est.min(bps);
        }
        self.remb = bps;
        self.clamp(cap)
    }

    /// Within [MIN_BPS, cap], cap being the quality preset's bitrate, so a later preset change
    /// starts from a real number, not an estimate that grew past every preset.
    fn clamp(&mut self, cap: u32) -> u32 {
        self.est = self.est.clamp(f64::from(MIN_BPS), f64::from(cap.max(MIN_BPS)));
        self.est.round() as u32
    }
}

#[derive(Serialize, Debug)]
pub struct MonitorInfo {
    pub i: usize,
    pub name: String,
    pub w: u32,
    pub h: u32,
    pub primary: bool,
}

/// Every monitor, in `Monitor::all()` order (the index is what the viewer's `monitor` message uses).
/// ponytail: index into an enumeration that can reorder on hot-plug; key by device name if that bites.
pub fn monitors() -> Vec<MonitorInfo> {
    Monitor::all()
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(i, m)| MonitorInfo {
            i,
            name: m.friendly_name().ok().filter(|n| !n.is_empty()).unwrap_or(format!("Display {}", i + 1)),
            w: m.width().unwrap_or(0),
            h: m.height().unwrap_or(0),
            primary: m.is_primary().unwrap_or(false),
        })
        .collect()
}

pub fn primary_index() -> usize {
    monitors().iter().position(|m| m.primary).unwrap_or(0)
}

/// Capture monitor `monitor` and encode to H.264 Annex-B (constrained baseline, browser-decodable)
/// at `QUALITIES[quality]`. Both may change mid-stream: capture and encoder restart (new IDR).
/// Publishes the captured monitor's rect into `rect` for input mapping.
/// Calls `send(frame_bytes, encoded_at)` once per encoded frame. Returns when `stop` becomes true
/// or on error. IDR on the first frame, whenever `want_idr` is set, and every ~2 seconds.
/// The bitrate follows `net_bps` (what `Bwe` says the network takes) up to the preset's.
pub fn stream(
    stop: &AtomicBool,
    monitor: &AtomicUsize,
    quality: &AtomicUsize,
    rect: &Mutex<Rect>,
    want_idr: &AtomicBool,
    net_bps: &AtomicU32,
    mut send: impl FnMut(Vec<u8>, Instant),
) -> Result<(), String> {
    // Frames are 8 MB (1080p) to 33 MB (4K): reuse their buffers instead of allocating per frame.
    let pool = FrameBufferPool::new(FRAME_BUFFERS);
    let mut cropped = Vec::new(); // odd-sized monitors: the even-sized part of the frame
    let (mut t, mut t_since) = (Timing::default(), Instant::now());
    while !stop.load(Ordering::Relaxed) {
        let (mi, qi) = (monitor.load(Ordering::Relaxed), quality.load(Ordering::Relaxed));
        let (_, bps, fps) = QUALITIES[qi.min(QUALITIES.len() - 1)];
        let all = Monitor::all().map_err(|e| e.to_string())?;
        let m = all.get(mi).or(all.first()).ok_or("no monitor")?;
        let r = (|| Ok::<_, xcap::XCapError>(Rect { x: m.x()?, y: m.y()?, w: m.width()? as i32, h: m.height()? as i32 }))();
        *rect.lock().unwrap() = r.map_err(|e| e.to_string())?;

        // DXGI desktop duplication: frames arrive only when the screen changes, capped at `fps`,
        // channel holds 1 frame so a slow encoder always gets the newest one (no latency build-up).
        // ponytail: still a GPU->CPU RGBA copy per frame; zero-copy needs a GPU encoder (NVENC/QSV/MF).
        let (recorder, frames) = m
            .video_recorder_with_options(xcap::VideoRecorderOptions::default().fps(fps).buffer_pool(pool.clone()))
            .map_err(|e| e.to_string())?;
        recorder.start().map_err(|e| e.to_string())?;

        // Seed with one screenshot: DXGI may deliver nothing while the screen is static.
        let img = m.capture_image().map_err(|e| e.to_string())?;
        let (mut w, mut h, mut rgba) = (img.width(), img.height(), img.into_raw());

        // Encoders start at the preset's bitrate, their ceiling (openh264 caps later raises at
        // the initial one), and `rate` then follows the network.
        let mut enc = new_encoder(bps, fps)?;
        let mut rate = bps;
        let mut yuv = YUVBuffer::new(0, 0); // sized with the encoder, on the first frame
        let mut dims = (0, 0);
        let mut last_idr = Instant::now();
        let mut fresh = true; // `rgba` holds a frame not yet encoded

        while !stop.load(Ordering::Relaxed)
            && monitor.load(Ordering::Relaxed) == mi
            && quality.load(Ordering::Relaxed) == qi
        {
            if !fresh {
                match frames.recv_timeout(FRAME_WAIT) {
                    Ok(f) if !f.raw.is_empty() => {
                        pool.recycle(std::mem::replace(&mut rgba, f.raw));
                        (w, h, fresh) = (f.width, f.height, true);
                    }
                    Ok(_) => continue, // HDR-only frame; SDR desktops never hit this
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(e) => return Err(format!("capture: {e}")),
                }
            }
            // swap first: a request must be used up even when the timer is due anyway.
            let keyframe_due = want_idr.swap(false, Ordering::Relaxed) || last_idr.elapsed() >= KEYFRAME_EVERY;
            if !fresh && !keyframe_due {
                continue; // static screen: send nothing
            }
            fresh = false;

            let (ew, eh) = (w & !1, h & !1); // H.264 needs even dimensions
            if (ew, eh) != dims {
                // Fresh encoder rather than openh264's in-place reinit, which can't grow past the initial size.
                enc = new_encoder(bps, fps)?;
                rate = bps;
                yuv = YUVBuffer::new(ew as usize, eh as usize);
                dims = (ew, eh);
                last_idr = Instant::now(); // first frame of a new encoder is an IDR
                t.idr += 1;
            } else if keyframe_due {
                enc.force_intra_frame();
                last_idr = Instant::now();
                t.idr += 1;
            }
            let want = bps.min(net_bps.load(Ordering::Relaxed)).max(MIN_BPS);
            if want != rate {
                set_bitrate(&mut enc, want)?;
                rate = want;
            }
            t.rate = rate;

            let src =if (ew, eh) == (w, h) {
                &rgba[..]
            } else {
                cropped.clear();
                for row in rgba.chunks(w as usize * 4).take(eh as usize) {
                    cropped.extend_from_slice(&row[..ew as usize * 4]);
                }
                &cropped[..]
            };
            let t0 = Instant::now();
            yuv.read_rgba8(RgbaSliceU8::new(src, (ew as usize, eh as usize)));
            let t1 = Instant::now();
            let bytes = enc.encode(&yuv).map_err(|e| e.to_string())?.to_vec();
            let t2 = Instant::now();
            if !bytes.is_empty() {
                t.bytes += bytes.len();
                send(bytes, t2);
            }
            t.frames += 1;
            t.convert += t1 - t0;
            t.encode += t2 - t1;
            t.encode_max = t.encode_max.max(t2 - t1);
            t.send += t2.elapsed();
            if t_since.elapsed() >= STATS_EVERY {
                t.log(t_since.elapsed().as_secs_f32());
                (t, t_since) = (Timing::default(), Instant::now());
            }
        }
        _ = recorder.stop();
    }
    Ok(())
}

fn new_encoder(bps: u32, fps: u32) -> Result<Encoder, String> {
    let cfg = EncoderConfig::new()
        .bitrate(BitRate::from_bps(bps))
        .max_frame_rate(FrameRate::from_hz(fps as f32))
        .rate_control_mode(RateControlMode::Bitrate)
        // Camera mode: 25 ms vs 63 ms per 1080p motion frame for ScreenContent (measured, NASM build).
        // Screen mode only wins on static frames, which DXGI capture never sends us.
        .usage_type(UsageType::CameraVideoRealTime)
        .profile(Profile::Baseline) // openh264 sets constraint_set1 => constrained baseline
        .complexity(Complexity::Low)
        .skip_frames(false); // never drop a frame for rate control: latency over bitrate accuracy
    Encoder::with_api_config(OpenH264API::from_source(), cfg).map_err(|e| e.to_string())
}

/// Changes a running encoder's target bitrate; the next frame already uses it.
fn set_bitrate(enc: &mut Encoder, bps: u32) -> Result<(), String> {
    let mut info = SBitrateInfo { iLayer: SPATIAL_LAYER_ALL, iBitrate: bps as i32 };
    // SAFETY: ENCODER_OPTION_BITRATE reads an SBitrateInfo, which outlives the call; the bitrate is
    // not a parameter the wrapper relies on (it sets it only at init).
    let rc = unsafe { enc.raw_api().set_option(ENCODER_OPTION_BITRATE, (&raw mut info).cast()) };
    if rc == 0 { Ok(()) } else { Err(format!("set bitrate {bps}: openh264 error {rc}")) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn first_frame_is_annexb_idr_with_baseline_sps() {
        let mut enc = super::new_encoder(6_000_000, 30).unwrap();
        let rgba: Vec<u8> = (0..64 * 64 * 4).map(|i| (i % 251) as u8).collect();
        let yuv = openh264::formats::YUVBuffer::from_rgba8_source(openh264::formats::RgbaSliceU8::new(&rgba, (64, 64)));
        let out = enc.encode(&yuv).unwrap().to_vec();

        assert!(out.starts_with(&[0, 0, 0, 1]) || out.starts_with(&[0, 0, 1]));
        let nals: Vec<&[u8]> = openh264::nal_units(&out)
            .map(|n| &n[n.iter().position(|&b| b == 1).unwrap() + 1..])
            .collect();
        assert!(nals.iter().any(|n| n[0] & 0x1f == 5), "no IDR NAL");
        let sps = nals.iter().find(|n| n[0] & 0x1f == 7).expect("no SPS");
        assert_eq!(sps[1], 66, "profile_idc should be baseline");
        assert_ne!(sps[2] & 0x40, 0, "constraint_set1 should be set (constrained baseline)");
    }

    #[test]
    fn set_bitrate_shrinks_output_mid_stream() {
        let mut enc = super::new_encoder(6_000_000, 30).unwrap();
        let mut f = 0u32;
        let mut frame = |enc: &mut openh264::encoder::Encoder| {
            // A detailed pattern scrolling diagonally: every frame changes, as when dragging a window.
            // (Pure noise doesn't work: it costs ~16 KB a frame even at the highest quantizer.)
            f += 1;
            let rgba: Vec<u8> = (0..320 * 240 * 4u32).map(|i| { let (x, y) = ((i / 4) % 320 + f * 3, (i / 4) / 320 + f); ((x ^ y) * (i % 4 + 1)) as u8 }).collect();
            let yuv = openh264::formats::YUVBuffer::from_rgba8_source(openh264::formats::RgbaSliceU8::new(&rgba, (320, 240)));
            enc.encode(&yuv).unwrap().to_vec().len()
        };
        let high: usize = (0..30).map(|_| frame(&mut enc)).skip(10).sum();
        super::set_bitrate(&mut enc, super::MIN_BPS).unwrap();
        let low: usize = (0..30).map(|_| frame(&mut enc)).skip(10).sum();
        assert!(low * 3 < high, "300 kbps sent {low} bytes vs {high} at 6 Mbps");
    }

    #[test]
    fn bwe_backs_off_on_loss_and_falling_remb_only() {
        let cap = 6_000_000;
        let mut b = super::Bwe::default();
        assert_eq!(b.on_loss(0.0, cap), cap, "starts at the preset");
        assert_eq!(b.on_loss(0.05, cap), cap, "2-10% loss holds");
        assert_eq!(b.on_loss(0.20, cap), 5_400_000, "20% loss: down 10%");
        assert_eq!(b.on_remb(9e6, cap), 5_400_000, "first REMB is never a fall");
        assert_eq!(b.on_remb(2e6, cap), 2_000_000, "falling REMB caps");
        assert_eq!(b.on_remb(8e6, cap), 2_000_000, "rising REMB doesn't raise");
        assert_eq!(b.on_loss(0.0, cap), 2_160_000, "no loss: up 8%");
        for _ in 0..100 { b.on_loss(1.0, cap); }
        assert_eq!(b.on_loss(1.0, cap), super::MIN_BPS, "floor");
    }
}
