use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use openh264::OpenH264API;
use openh264::encoder::{BitRate, Complexity, Encoder, EncoderConfig, FrameRate, Profile, RateControlMode, UsageType};
use openh264::formats::{RgbaSliceU8, YUVBuffer};
use serde::Serialize;
use xcap::Monitor;

use crate::input::Rect;

// ponytail: timed IDR every 2 s because we have no PLI handling; answer RTCP PLI (call force_intra_frame) instead.
const KEYFRAME_EVERY: Duration = Duration::from_secs(2);

/// `(name, bits/s, fps)` per PROTOCOL §3 `quality`. Index 1 (balanced) is the default.
pub const QUALITIES: [(&str, u32, u32); 3] = [("quality", 12_000_000, 30), ("balanced", 6_000_000, 30), ("speed", 2_500_000, 20)];
pub const DEFAULT_QUALITY: usize = 1;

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
/// Calls `send(frame_bytes, frame_duration)` once per encoded frame. Returns when `stop` becomes true
/// or on error. IDR on the first frame and then every ~2 seconds.
pub fn stream(
    stop: &AtomicBool,
    monitor: &AtomicUsize,
    quality: &AtomicUsize,
    rect: &Mutex<Rect>,
    mut send: impl FnMut(Vec<u8>, Duration),
) -> Result<(), String> {
    let mut last_sent = Instant::now();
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
            .video_recorder_with_options(xcap::VideoRecorderOptions::default().fps(fps))
            .map_err(|e| e.to_string())?;
        recorder.start().map_err(|e| e.to_string())?;

        // Seed with one screenshot: DXGI may deliver nothing while the screen is static.
        let img = m.capture_image().map_err(|e| e.to_string())?;
        let (mut w, mut h, mut rgba) = (img.width(), img.height(), img.into_raw());

        let mut enc = new_encoder(bps, fps)?;
        let mut dims = (0, 0);
        let mut last_idr = Instant::now();
        let mut fresh = true; // `rgba` holds a frame not yet encoded

        while !stop.load(Ordering::Relaxed)
            && monitor.load(Ordering::Relaxed) == mi
            && quality.load(Ordering::Relaxed) == qi
        {
            if !fresh {
                match frames.recv_timeout(Duration::from_millis(100)) {
                    Ok(f) if !f.raw.is_empty() => (w, h, rgba, fresh) = (f.width, f.height, f.raw, true),
                    Ok(_) => continue, // HDR-only frame; SDR desktops never hit this
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(e) => return Err(format!("capture: {e}")),
                }
            }
            let keyframe_due = last_idr.elapsed() >= KEYFRAME_EVERY;
            if !fresh && !keyframe_due {
                continue; // static screen: send nothing
            }
            fresh = false;

            let (ew, eh) = (w & !1, h & !1); // H.264 needs even dimensions
            if (ew, eh) != dims {
                // Fresh encoder rather than openh264's in-place reinit, which can't grow past the initial size.
                enc = new_encoder(bps, fps)?;
                dims = (ew, eh);
                last_idr = Instant::now(); // first frame of a new encoder is an IDR
            } else if keyframe_due {
                enc.force_intra_frame();
                last_idr = Instant::now();
            }

            let yuv = if (ew, eh) == (w, h) {
                YUVBuffer::from_rgba8_source(RgbaSliceU8::new(&rgba, (w as usize, h as usize)))
            } else {
                let row = w as usize * 4;
                let cropped: Vec<u8> = rgba.chunks(row).take(eh as usize).flat_map(|r| &r[..ew as usize * 4]).copied().collect();
                YUVBuffer::from_rgba8_source(RgbaSliceU8::new(&cropped, (ew as usize, eh as usize)))
            };
            let bytes = enc.encode(&yuv).map_err(|e| e.to_string())?.to_vec();
            if !bytes.is_empty() {
                send(bytes, last_sent.elapsed());
                last_sent = Instant::now();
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
}
