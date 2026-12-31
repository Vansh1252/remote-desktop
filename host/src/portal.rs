//! Linux with a Wayland desktop (GNOME, KDE Plasma). The desktop asks the user once, in its own window, whether
//! RemoteDesk may see the screen and control it (the RemoteDesktop portal); the picture then comes over PipeWire
//! and input goes back through the portal. The answer is remembered, so later starts don't ask.
//! shortcut: desktops without that portal (Sway, Hyprland) can't be shared; ScreenCast alone would give view-only.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ashpd::desktop::remote_desktop::{Axis as Wheel, DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions};
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, Session};
use enigo::{Axis, Button, Coordinate, Direction, InputError, InputResult, Key, Keyboard, Mouse};
use futures_util::StreamExt;
use pipewire as pw;
use pw::spa::buffer::ChunkFlags;
use pw::spa::buffer::meta::MetaCursor;
use pw::spa::param::ParamType;
use pw::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{ChoiceValue, Object, Pod, Property, Value, object, property};
use pw::spa::sys;
use pw::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes};
use tokio::runtime::Handle;

use crate::capture::{Frame, MonitorInfo};
use crate::input::Rect;

/// How long the desktop may take to send the first picture.
const FIRST_FRAME: Duration = Duration::from_secs(5);
/// evdev codes of the first three mouse buttons (linux/input-event-codes.h).
const BTN_LEFT: i32 = 0x110;
const BTN_RIGHT: i32 = 0x111;
const BTN_MIDDLE: i32 = 0x112;
/// X11 keycodes of the left Shift and Insert keys.
const X_SHIFT: u16 = 50;
const X_INSERT: u16 = 118;

/// What the user allowed, for as long as the host runs.
#[derive(Clone)]
pub(crate) struct Portal(Arc<Inner>);

struct Inner {
    rt: Handle,
    remote: RemoteDesktop,
    cast: Screencast,
    session: Session<RemoteDesktop>,
    /// PipeWire node and place of each monitor the user shared.
    screens: Vec<(u32, Rect)>,
    /// Where the pointer is; None while it is on none of `screens`.
    pointer: Mutex<Option<(i32, i32)>>,
    /// The desktop ended it: "Stop" in its panel, or the screen was locked.
    closed: AtomicBool,
}

static CURRENT: Mutex<Option<Portal>> = Mutex::new(None);

pub(crate) fn current() -> Option<Portal> {
    CURRENT.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

pub(crate) fn monitors() -> Vec<MonitorInfo> {
    let Some(p) = current() else { return vec![] };
    let info = |(i, (_, r)): (usize, &(u32, Rect))| MonitorInfo {
        i,
        name: format!("Display {}", i + 1),
        w: r.w as u32,
        h: r.h as u32,
        primary: i == 0,
    };
    p.0.screens.iter().enumerate().map(info).collect()
}

/// Lets a later start skip the question. Good for one use: every start gets a new one.
fn token_path() -> PathBuf {
    dirs::config_dir().unwrap_or_default().join("RemoteDesk").join("screen-permission")
}

impl Portal {
    /// Asks the desktop for the screen, mouse and keyboard. Blocks until the user answered.
    pub(crate) fn open(rt: &Handle) -> Result<Portal, String> {
        // One at a time: a second start (auto-start still waiting for the answer, and a click) must not take over
        // from the first, or end it.
        static OPENING: Mutex<()> = Mutex::new(());
        let _one = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
        if current().is_some_and(|p| !p.0.closed.load(Ordering::Relaxed)) {
            return Err("This PC is already sharing its screen.".into());
        }
        let ask = async {
            let (p, control) = Self::ask(rt.clone()).await?;
            if !control {
                _ = p.0.session.close().await;
            }
            Ok((p, control))
        };
        let (p, control) = rt.block_on(ask).map_err(|e| match e {
            ashpd::Error::Response(_) => "You didn't allow screen sharing in the window your desktop showed.".to_owned(),
            ashpd::Error::PortalNotFound(_) => {
                "This desktop doesn't let apps share and control the screen. GNOME and KDE Plasma do; elsewhere, log in to an X11 (Xorg) session.".to_owned()
            }
            e => format!("Your desktop refused screen sharing: {e}"),
        })?;
        // GNOME's switch for it is off until the user turns it on, and easily missed.
        if !control {
            return Err("You shared the screen but not control of it. Start sharing again and turn on “Allow Remote Interaction” in the window your desktop shows. (To let people only watch, switch off control in RemoteDesk instead.)".into());
        }
        *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Some(p.clone());
        Ok(p)
    }

    /// Also returns whether the mouse and keyboard were allowed. Only then is the answer remembered.
    async fn ask(rt: Handle) -> ashpd::Result<(Portal, bool)> {
        let (remote, cast) = (RemoteDesktop::new().await?, Screencast::new().await?);
        let session = remote.create_session(Default::default()).await?;
        let token = std::fs::read_to_string(token_path()).ok().and_then(|t| crate::unseal(t.trim()).ok());
        let devices = SelectDevicesOptions::default()
            .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
            .set_persist_mode(PersistMode::ExplicitlyRevoked)
            .set_restore_token(token.as_deref());
        remote.select_devices(&session, devices).await?.response()?;
        // The pointer comes beside the picture where the desktop can do that: the viewer draws its own.
        let modes = cast.available_cursor_modes().await?;
        let cursor = if modes.contains(CursorMode::METADATA) { CursorMode::METADATA } else { CursorMode::EMBEDDED };
        let sources =
            SelectSourcesOptions::default().set_sources(SourceType::MONITOR).set_multiple(true).set_cursor_mode(cursor);
        cast.select_sources(&session, sources).await?.response()?;
        log::info!("asking the desktop to share the screen (answer in the window it shows)");
        let got = remote.start(&session, None, Default::default()).await?.response()?;
        let control = got.devices().contains(DeviceType::KEYBOARD | DeviceType::POINTER);
        if let Some(t) = got.restore_token().filter(|_| control) {
            save_token(t).unwrap_or_else(|e| log::warn!("screen permission not remembered: {e}"));
        }
        let place = |s: &ashpd::desktop::screencast::Stream| {
            let ((x, y), (w, h)) = (s.position().unwrap_or_default(), s.size().unwrap_or_default());
            (s.pipe_wire_node_id(), Rect { x, y, w, h })
        };
        let mut screens: Vec<_> = got.streams().iter().map(place).collect();
        screens.sort_by_key(|(_, r)| (r.x, r.y));
        let (pointer, closed) = (Mutex::default(), AtomicBool::new(false));
        Ok((Portal(Arc::new(Inner { rt, remote, cast, session, screens, pointer, closed })), control))
    }

    /// Runs `f` once if the desktop ends the sharing by itself.
    pub(crate) fn on_closed(&self, f: impl FnOnce() + Send + 'static) {
        let p = self.clone();
        self.0.rt.spawn(async move {
            let Ok(mut closed) = p.0.session.receive_closed().await else { return };
            // `close` marks it first, so that our own closing isn't reported.
            if closed.next().await.is_some() && !p.0.closed.swap(true, Ordering::Relaxed) {
                log::warn!("the desktop ended screen sharing");
                f();
            }
        });
    }

    pub(crate) fn close(&self) {
        *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = None;
        if !self.0.closed.swap(true, Ordering::Relaxed) {
            _ = self.0.rt.block_on(self.0.session.close());
        }
    }

    fn call(&self, f: impl Future<Output = ashpd::Result<()>>) -> InputResult<()> {
        if self.0.closed.load(Ordering::Relaxed) {
            return Err(InputError::Simulate("the desktop ended screen sharing"));
        }
        self.0.rt.block_on(f).map_err(|e| {
            log::warn!("input: portal: {e}");
            InputError::Simulate("the desktop refused it")
        })
    }

    /// `press` with Pressed, Released, or one after the other.
    fn each(&self, d: Direction, press: impl AsyncFn(KeyState) -> ashpd::Result<()>) -> InputResult<()> {
        if d != Direction::Release {
            self.call(press(KeyState::Pressed))?;
        }
        if d != Direction::Press {
            self.call(press(KeyState::Released))?;
        }
        Ok(())
    }
}

fn save_token(token: &str) -> Result<(), Box<dyn std::error::Error>> {
    let path = token_path();
    std::fs::create_dir_all(path.parent().ok_or("no folder")?)?;
    Ok(std::fs::write(path, crate::seal(token)?)?)
}

impl Mouse for Portal {
    fn button(&mut self, button: Button, d: Direction) -> InputResult<()> {
        let b = match button {
            Button::Left => BTN_LEFT,
            Button::Right => BTN_RIGHT,
            Button::Middle => BTN_MIDDLE,
            _ => return Err(InputError::InvalidInput("no such button")),
        };
        let i = &self.0;
        self.each(d, async |s| i.remote.notify_pointer_button(&i.session, b, s, Default::default()).await)
    }

    /// Only absolute moves: nothing here sends others.
    fn move_mouse(&mut self, x: i32, y: i32, _: Coordinate) -> InputResult<()> {
        let i = &self.0;
        let inside = |r: &Rect| (r.x..r.x + r.w).contains(&x) && (r.y..r.y + r.h).contains(&y);
        let (node, r) = i.screens.iter().find(|(_, r)| inside(r)).ok_or(InputError::InvalidInput("off the screen"))?;
        let (x, y) = (f64::from(x - r.x), f64::from(y - r.y));
        self.call(i.remote.notify_pointer_motion_absolute(&i.session, *node, x, y, Default::default()))
    }

    fn scroll(&mut self, n: i32, axis: Axis) -> InputResult<()> {
        let axis = if axis == Axis::Vertical { Wheel::Vertical } else { Wheel::Horizontal };
        let i = &self.0;
        self.call(i.remote.notify_pointer_axis_discrete(&i.session, axis, n, Default::default()))
    }

    fn main_display(&self) -> InputResult<(i32, i32)> {
        self.0.screens.first().map(|(_, r)| (r.w, r.h)).ok_or(InputError::Simulate("no screen"))
    }

    fn location(&self) -> InputResult<(i32, i32)> {
        self.0.pointer.lock().unwrap().ok_or(InputError::Simulate("the pointer is somewhere else"))
    }
}

impl Keyboard for Portal {
    /// GNOME only types characters its keyboard layout has, and says nothing about the others; those it gets pasted.
    /// shortcut: plain ASCII is taken to be on every layout, so English doesn't type while a Russian or Greek layout is
    /// active; ask Xwayland for the layout's characters if that comes up.
    fn fast_text(&mut self, text: &str) -> InputResult<Option<()>> {
        if !text.is_ascii() {
            return crate::platform::paste(text, || {
                self.raw(X_SHIFT, Direction::Press)?;
                let insert = self.raw(X_INSERT, Direction::Click);
                self.raw(X_SHIFT, Direction::Release)?;
                Ok(insert?)
            })
            .map(Some)
            .map_err(|e: Box<dyn std::error::Error>| {
                log::warn!("input: paste: {e}");
                InputError::Simulate("pasting it failed")
            });
        }
        let i = &self.0;
        for c in text.chars() {
            let k = c as i32; // an ASCII character's X11 number is its own
            self.each(Direction::Click, async |s| {
                i.remote.notify_keyboard_keysym(&i.session, k, s, Default::default()).await
            })?;
        }
        Ok(Some(()))
    }

    fn key(&mut self, _: Key, _: Direction) -> InputResult<()> {
        Err(InputError::InvalidInput("keys go through raw()"))
    }

    /// `keycode` as X11 counts them, like enigo on X11: evdev's + 8.
    fn raw(&mut self, keycode: u16, d: Direction) -> InputResult<()> {
        let (i, k) = (&self.0, i32::from(keycode) - 8);
        self.each(d, async |s| i.remote.notify_keyboard_keycode(&i.session, k, s, Default::default()).await)
    }
}

/// The newest picture, handed from PipeWire's thread to the encoder's. A slow encoder skips pictures, never
/// gets old ones.
#[derive(Default)]
struct Slot {
    state: Mutex<(Option<Frame>, Option<String>)>,
    changed: Condvar,
}

impl Slot {
    fn fail(&self, e: String) {
        self.state.lock().unwrap().1 = Some(e);
        self.changed.notify_one();
    }
}

/// One monitor being captured.
pub(crate) struct Screen {
    slot: Arc<Slot>,
    quit: pw::channel::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Screen {
    /// Starts capturing monitor `mi`, or the first one if there is none by that number, at up to `fps`.
    pub(crate) fn open(mi: usize, fps: u32) -> Result<(Screen, Rect, Frame), String> {
        let p = current().ok_or("the screen isn't shared")?;
        let i = &p.0;
        if i.closed.load(Ordering::Relaxed) {
            return Err("the desktop ended screen sharing".into());
        }
        let &(node, rect) = i.screens.get(mi).or(i.screens.first()).ok_or("no monitor")?;
        let fd = i.rt.block_on(i.cast.open_pipe_wire_remote(&i.session, Default::default()));
        let fd = fd.map_err(|e| format!("PipeWire: {e}"))?;
        let slot = Arc::new(Slot::default());
        let (quit, on_quit) = pw::channel::channel();
        let (s, inner) = (slot.clone(), p.0.clone());
        let thread = std::thread::spawn(move || {
            let end = receive(fd, node, rect, fps, &s, inner, on_quit);
            s.fail(end.err().map_or("the picture ended".into(), |e| format!("PipeWire: {e}")));
        });
        let mut screen = Screen { slot, quit, thread: Some(thread) };
        let mut frame = Frame { w: 0, h: 0, rgba: vec![] };
        if !screen.next(&mut frame, FIRST_FRAME)? {
            return Err("the desktop sent no picture".into());
        }
        // A desktop that didn't say how big the monitor is: as big as its picture.
        let size = if rect.w > 0 { (rect.w, rect.h) } else { (frame.w as i32, frame.h as i32) };
        Ok((screen, Rect { w: size.0, h: size.1, ..rect }, frame))
    }

    /// Waits up to `wait` for the picture to change; true if `frame` now holds a new one.
    pub(crate) fn next(&mut self, frame: &mut Frame, wait: Duration) -> Result<bool, String> {
        let deadline = Instant::now() + wait;
        let mut state = self.slot.state.lock().unwrap();
        loop {
            // GNOME also sends pictures in which nothing changed.
            if let Some(f) = state.0.take().filter(|f| f.rgba != frame.rgba) {
                *frame = f;
                return Ok(true);
            }
            if let Some(e) = &state.1 {
                return Err(e.clone());
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
                return Ok(false);
            };
            state = self.slot.changed.wait_timeout(state, left).unwrap().0;
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            _ = t.join();
        }
    }
}

/// Runs PipeWire's loop until `quit`, putting pictures of `node` into `slot`.
fn receive(
    fd: std::os::fd::OwnedFd,
    node: u32,
    rect: Rect,
    fps: u32,
    slot: &Arc<Slot>,
    portal: Arc<Inner>,
    quit: pw::channel::Receiver<()>,
) -> Result<(), Box<dyn std::error::Error>> {
    pw::init();
    let main = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main, None)?;
    let core = context.connect_fd_rc(fd, None)?;
    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Screen",
    };
    let stream = pw::stream::StreamRc::new(core, "RemoteDesk", props)?;
    let l = main.clone();
    let _quit = quit.attach(main.loop_(), move |()| l.quit());

    let (s, s2) = (slot.clone(), slot.clone());
    let _listener = stream
        .add_local_listener_with_user_data(VideoInfoRaw::default())
        .state_changed(move |_, _, _, new| {
            if let pw::stream::StreamState::Error(e) = new {
                s2.fail(format!("PipeWire: {e}"));
            }
        })
        .param_changed(|stream, format, id, param| {
            let Some(param) = param.filter(|_| id == ParamType::Format.as_raw()) else { return };
            if let Err(e) = format.parse(param) {
                return log::warn!("PipeWire: video format: {e}");
            }
            // Ask for the pointer beside the picture. The size must leave room for its image, which we don't use.
            let bytes = |side: i32| {
                (size_of::<sys::spa_meta_cursor>() + size_of::<sys::spa_meta_bitmap>()) as i32 + side * side * 4
            };
            let size = ChoiceEnum::Range { default: bytes(64), min: bytes(1), max: bytes(1024) };
            let cursor = pod(Object {
                type_: SpaTypes::ObjectParamMeta.as_raw(),
                id: ParamType::Meta.as_raw(),
                properties: vec![
                    Property::new(sys::SPA_PARAM_META_type, Value::Id(Id(sys::SPA_META_Cursor))),
                    Property::new(
                        sys::SPA_PARAM_META_size,
                        Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), size))),
                    ),
                ],
            });
            let asked = Pod::from_bytes(&cursor).map(|p| stream.update_params(&mut [p]));
            if !matches!(asked, Some(Ok(()))) {
                log::warn!("PipeWire: no pointer position");
            }
        })
        .process(move |stream, format| {
            // Only the newest buffer matters.
            let mut buffer = None;
            while let Some(b) = stream.dequeue_buffer() {
                buffer = Some(b);
            }
            let Some(mut b) = buffer else { return };
            let (w, h) = (format.size().width, format.size().height);
            if let Some(c) = b.find_meta::<MetaCursor>().filter(|_| w > 0 && h > 0) {
                // In the picture's pixels, which a scaled monitor has more of than `rect`.
                let at = |v: i32, from: u32, to: i32| (i64::from(v) * i64::from(to) / i64::from(from)) as i32;
                let p = c.position();
                *portal.pointer.lock().unwrap() =
                    c.is_valid().then(|| (rect.x + at(p.x, w, rect.w), rect.y + at(p.y, h, rect.h)));
            }
            let Some(data) = b.datas_mut().first_mut() else { return };
            let (chunk, stride) = (data.chunk(), data.chunk().stride() as usize);
            // A buffer with only a pointer move has no picture.
            if chunk.size() == 0 || chunk.flags().contains(ChunkFlags::CORRUPTED) {
                return;
            }
            let (offset, bgr) =
                (chunk.offset() as usize, matches!(format.format(), VideoFormat::BGRx | VideoFormat::BGRA));
            let Some(rgba) = data.data().and_then(|d| copy(d.get(offset..)?, stride, w as usize, h as usize, bgr))
            else {
                return log::warn!("PipeWire: a {w}x{h} picture with {stride} bytes a line doesn't fit its buffer");
            };
            s.state.lock().unwrap().0 = Some(Frame { w, h, rgba });
            s.changed.notify_one();
        })
        .register()?;

    // No DMA-BUF: every desktop then sends plain memory.
    let rate = |num| Fraction { num, denom: 1 };
    let size = |width, height| Rectangle { width, height };
    let format = pod(object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        property!(FormatProperties::MediaType, Id, MediaType::Video),
        property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA
        ),
        property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            size(1920, 1080),
            size(1, 1),
            size(16384, 16384)
        ),
        property!(FormatProperties::VideoFramerate, Choice, Range, Fraction, rate(fps), rate(0), rate(fps)),
        property!(FormatProperties::VideoMaxFramerate, Choice, Range, Fraction, rate(fps), rate(1), rate(fps)),
    ));
    stream.connect(
        pw::spa::utils::Direction::Input,
        Some(node),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut [Pod::from_bytes(&format).ok_or("bad format request")?],
    )?;
    main.run();
    _ = stream.disconnect();
    Ok(())
}

fn pod(o: Object) -> Vec<u8> {
    let out = PodSerializer::serialize(std::io::Cursor::new(vec![]), &Value::Object(o));
    out.expect("writing to memory").0.into_inner()
}

/// `h` lines of `w` pixels, `stride` bytes apart in `src`, as RGBA. None if they don't fit in `src`.
fn copy(src: &[u8], stride: usize, w: usize, h: usize, bgr: bool) -> Option<Vec<u8>> {
    let line = w * 4;
    if line == 0 || h == 0 || stride < line || src.len() < stride * (h - 1) + line {
        return None;
    }
    let mut out = Vec::with_capacity(line * h);
    for row in src.chunks(stride).take(h) {
        out.extend_from_slice(&row[..line]);
    }
    if bgr {
        for p in out.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_padded_bgr_lines() {
        // Two lines of one pixel, padded to 6 bytes; the last line has no padding.
        let src = [1, 2, 3, 0, 9, 9, 4, 5, 6, 0];
        assert_eq!(copy(&src, 6, 1, 2, true), Some(vec![3, 2, 1, 0, 6, 5, 4, 0]));
        assert_eq!(copy(&src, 6, 1, 2, false), Some(vec![1, 2, 3, 0, 4, 5, 6, 0]));
        assert_eq!(copy(&src, 6, 1, 3, true), None, "a third line isn't there");
        assert_eq!(copy(&src, 3, 1, 2, true), None, "lines overlap");
        assert_eq!(copy(&[], 0, 0, 0, true), None);
    }
}
