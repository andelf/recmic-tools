//! recmic — Linux port of the Olympus DR-Series (07b4:0256) HID tools.
//!
//! Reads raw HID interrupt reports from the device's custom (boot protocol 0),
//! mouse (2) and boot-keyboard (1) HID interfaces via nusb, detaching the
//! kernel drivers so the device's keys/wheel do not propagate to the desktop,
//! and replays mapped button actions through a uinput virtual keyboard/mouse.
//!
//! Modes:
//!   recmic monitor   parse + print button transitions (port of keys_monitor.py)
//!   recmic run       perform configured actions (see linux/README.md for the table)
use anyhow::{bail, Context, Result};
use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, EventType, InputEvent, KeyCode, RelativeAxisCode};
use nusb::transfer::{In, Interrupt};
use nusb::MaybeFuture;
use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const DEFAULT_VID: u16 = 0x07b4;
const DEFAULT_PID: u16 = 0x0256;

// USB descriptor constants, so the enumeration predicates read as decisions.
const HID_CLASS: u8 = 3;
const PROTO_PANEL: u8 = 0; // IF0: the 32-button panel we decode
const PROTO_MOUSE: u8 = 2; // IF5: trackball — deliberately left to usbhid
const EP_IN: u8 = 0x80;
const XFER_TYPE_MASK: u8 = 0x03;
const XFER_INTERRUPT: u8 = 0x03;

/// IF0's report descriptor declares no report IDs: input bytes 0..=3 are ONE
/// 32-button bitmap — Button N is bit (N-1), LSB first. The authoritative
/// button↔physical mapping, cross-checked against the Windows/pywinusb
/// coordinates (same buttons, +1-byte report-ID prefix), is
/// docs/report_descriptor.md.
fn label(n: u32) -> Option<&'static str> {
    Some(match n {
        1 => "SLIDER_STOP",       // slide detent: 停止
        2 => "SLIDER_PLAY",       // slide detent: 播放 (default; constant bit)
        3 => "REW",               // body button
        4 => "FF",                // body button
        5 => "SLIDER_REC",        // slide detent: 录制
        11 => "NEW",
        12 => "FAST_BACKWARD",    // slide spring detent 快退: hold, springs back to 播放
        13 => "VOL_DOWN",         // rocker (IF5 mirrors it as a mouse button)
        14 => "VOL_UP",           // rocker (IF5 mirrors it as a mouse button)
        15 => "F1",
        16 => "F2",
        20 => "F3",
        21 => "MOUSE_LEFT",       // left of the arch wheel (IF5 also reports it)
        22 => "MOUSE_RIGHT",      // right of the arch wheel
        23 => "F4",
        24 => "BACK",             // rear key
        25 => "INSERT_OVER",
        _ => return None,
    })
}

/// The 32-button bitmap from bytes 0..=3 (short reads zero-pad).
fn panel_bitmap(buf: &[u8]) -> u32 {
    let mut b = [0u8; 4];
    let k = buf.len().min(4);
    b[..k].copy_from_slice(&buf[..k]);
    u32::from_le_bytes(b)
}

/// US-layout letters this tool types: ONE table drives both the uinput
/// attribute set and char_key() (evdev letter codes are not contiguous).
const LETTERS: [(char, KeyCode); 26] = [
    ('A', KeyCode::KEY_A),
    ('B', KeyCode::KEY_B),
    ('C', KeyCode::KEY_C),
    ('D', KeyCode::KEY_D),
    ('E', KeyCode::KEY_E),
    ('F', KeyCode::KEY_F),
    ('G', KeyCode::KEY_G),
    ('H', KeyCode::KEY_H),
    ('I', KeyCode::KEY_I),
    ('J', KeyCode::KEY_J),
    ('K', KeyCode::KEY_K),
    ('L', KeyCode::KEY_L),
    ('M', KeyCode::KEY_M),
    ('N', KeyCode::KEY_N),
    ('O', KeyCode::KEY_O),
    ('P', KeyCode::KEY_P),
    ('Q', KeyCode::KEY_Q),
    ('R', KeyCode::KEY_R),
    ('S', KeyCode::KEY_S),
    ('T', KeyCode::KEY_T),
    ('U', KeyCode::KEY_U),
    ('V', KeyCode::KEY_V),
    ('W', KeyCode::KEY_W),
    ('X', KeyCode::KEY_X),
    ('Y', KeyCode::KEY_Y),
    ('Z', KeyCode::KEY_Z),
];

/// Minimal US-layout map for the strings this tool types.
fn char_key(ch: char) -> Option<(KeyCode, bool)> {
    if ch == ' ' {
        return Some((KeyCode::KEY_SPACE, false));
    }
    let up = ch.to_ascii_uppercase();
    LETTERS
        .iter()
        .find(|(c, _)| *c == up)
        .map(|(_, code)| (*code, ch.is_ascii_uppercase()))
}

/// Virtual keyboard+mouse emitted through uinput.
struct Out {
    dev: Mutex<VirtualDevice>,
}

impl Out {
    fn new() -> Result<Self> {
        let keys: AttributeSet<KeyCode> = LETTERS
            .iter()
            .map(|(_, k)| *k)
            .chain([
                KeyCode::KEY_ESC,
                KeyCode::KEY_ENTER,
                KeyCode::KEY_BACKSPACE,
                KeyCode::KEY_LEFTCTRL,
                KeyCode::KEY_LEFTSHIFT,
                KeyCode::KEY_SPACE,
                KeyCode::KEY_RIGHTALT,
            ])
            .collect();
        let rel: AttributeSet<RelativeAxisCode> = [
            RelativeAxisCode::REL_WHEEL,
            RelativeAxisCode::REL_WHEEL_HI_RES,
        ]
        .into_iter()
        .collect();

        let dev = VirtualDevice::builder()
            .context("open /dev/uinput failed — install the uinput rule from linux/udev/99-recmic.rules (see linux/README.md)")?
            .name("recmic-virtual")
            .with_keys(&keys)
            .context("declare keys on uinput device")?
            .with_relative_axes(&rel)
            .context("declare wheel axes on uinput device")?
            .build()
            .context("UI_DEV_CREATE for recmic-virtual")?;
        Ok(Out { dev: Mutex::new(dev) })
    }

    fn send(&self, events: &[InputEvent]) {
        let _ = self
            .dev
            .lock()
            .expect("uinput lock poisoned")
            .emit(events);
    }

    fn key(&self, code: KeyCode, down: i32) {
        self.send(&[
            InputEvent::new_now(EventType::KEY.0, code.0, down),
            InputEvent::new_now(EventType::SYNCHRONIZATION.0, 0, 0),
        ]);
    }

    /// Press+release in one event frame (one write syscall).
    fn tap(&self, code: KeyCode) {
        self.send(&[
            InputEvent::new_now(EventType::KEY.0, code.0, 1),
            InputEvent::new_now(EventType::KEY.0, code.0, 0),
            InputEvent::new_now(EventType::SYNCHRONIZATION.0, 0, 0),
        ]);
    }

    /// Tap `key` with held `modifiers` (pynput hotkey equivalent).
    fn combo(&self, mods: &[KeyCode], key: KeyCode) {
        let mut ev = Vec::with_capacity(2 + 2 * mods.len() + 1);
        for m in mods {
            ev.push(InputEvent::new_now(EventType::KEY.0, m.0, 1));
        }
        ev.push(InputEvent::new_now(EventType::KEY.0, key.0, 1));
        ev.push(InputEvent::new_now(EventType::KEY.0, key.0, 0));
        for m in mods.iter().rev() {
            ev.push(InputEvent::new_now(EventType::KEY.0, m.0, 0));
        }
        ev.push(InputEvent::new_now(EventType::SYNCHRONIZATION.0, 0, 0));
        self.send(&ev);
    }

    /// One notch of scrolling; sign = direction.
    fn wheel(&self, notches: i32) {
        self.send(&[
            InputEvent::new_now(EventType::RELATIVE.0, RelativeAxisCode::REL_WHEEL.0, notches),
            InputEvent::new_now(
                EventType::RELATIVE.0,
                RelativeAxisCode::REL_WHEEL_HI_RES.0,
                notches * 120,
            ),
            InputEvent::new_now(EventType::SYNCHRONIZATION.0, 0, 0),
        ]);
    }

    fn type_text(&self, text: &str) {
        for ch in text.chars() {
            match char_key(ch) {
                Some((code, true)) => self.combo(&[KeyCode::KEY_LEFTSHIFT], code),
                Some((code, false)) => self.tap(code),
                None => eprintln!("recmic: no keymap entry for {ch:?}, skipped"),
            }
            thread::sleep(Duration::from_millis(3));
        }
    }
}

/// Live hold-to-repeat threads, keyed by button name.
type Repeats = Arc<Mutex<HashMap<&'static str, Arc<AtomicBool>>>>;

/// Spawn a repeat thread. The first action fires immediately, so a quick tap
/// still produces one event; holding repeats after `initial` every `period`.
fn add_repeat(
    repeats: &Repeats,
    out: Arc<Out>,
    name: &'static str,
    initial: Duration,
    period: Duration,
    tick: impl Fn(&Out) + Send + 'static,
) {
    let stop = Arc::new(AtomicBool::new(false));
    repeats.lock().unwrap().insert(name, stop.clone());
    thread::spawn(move || {
        tick(&out);
        thread::sleep(initial);
        while !stop.load(Ordering::Relaxed) {
            tick(&out);
            thread::sleep(period);
        }
    });
    eprintln!("recmic: {name} repeat started");
}

fn drop_repeat(repeats: &Repeats, name: &str) {
    if let Some(flag) = repeats.lock().unwrap().remove(name) {
        flag.store(true, Ordering::Relaxed);
    }
}

/// dictation.py key actions, minus the ASR pipeline — dictation itself is the
/// system IME, triggered by the FAST_BACKWARD arm below.
fn run_actions() -> impl Fn(&'static str, bool) + Send + Sync + 'static {
    let out = Arc::new(
        Out::new().expect("uinput unavailable in run mode; use `recmic monitor` to only observe"),
    );
    let repeats: Repeats = Arc::new(Mutex::new(HashMap::new()));

    move |name: &'static str, pressed: bool| {
        let o = &*out;
        match (name, pressed) {
            ("NEW", true) | ("BACK", true) => o.combo(&[], KeyCode::KEY_ESC),
            ("F1", true) => o.combo(&[KeyCode::KEY_LEFTCTRL], KeyCode::KEY_C),
            ("F2", true) => o.type_text("continue"),
            ("F3", true) => o.combo(&[KeyCode::KEY_LEFTCTRL], KeyCode::KEY_ENTER),
            ("REW", true) => o.combo(&[], KeyCode::KEY_ENTER),
            ("F4", true) => add_repeat(
                &repeats,
                out.clone(),
                name,
                Duration::from_millis(400),
                Duration::from_millis(1000 / 22),
                |o| o.tap(KeyCode::KEY_BACKSPACE),
            ),
            ("FF", true) => add_repeat(
                &repeats,
                out.clone(),
                name,
                Duration::from_millis(300),
                Duration::from_millis(80),
                |o| o.wheel(-1),
            ),
            ("INSERT_OVER", true) => add_repeat(
                &repeats,
                out.clone(),
                name,
                Duration::from_millis(300),
                Duration::from_millis(80),
                |o| o.wheel(1),
            ),
            ("F4" | "FF" | "INSERT_OVER", false) => drop_repeat(&repeats, name),
            // Slide-spring 快退 detent is a perfect push-to-talk: the physical
            // hold-down / auto-spring-release maps straight onto a modifier key
            // press+release. We emit RightAlt so the system's existing dictation
            // IME (which binds RightAlt by default) is triggered for free —
            // no ASR pipeline needed on our side.
            ("FAST_BACKWARD", true) => {
                eprintln!("recmic: REC start -> RightAlt down");
                o.key(KeyCode::KEY_RIGHTALT, 1);
            }
            ("FAST_BACKWARD", false) => {
                eprintln!("recmic: REC stop  -> RightAlt up");
                o.key(KeyCode::KEY_RIGHTALT, 0);
            }
            _ => {}
        }
    }
}

fn main() -> Result<()> {
    let mut monitor = false;
    let mut vid = DEFAULT_VID;
    let mut pid = DEFAULT_PID;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "monitor" => monitor = true,
            "run" => {}
            "--vid" => {
                i += 1;
                vid = u16::from_str_radix(trim_hex(&args[i]), 16)?;
            }
            "--pid" => {
                i += 1;
                pid = u16::from_str_radix(trim_hex(&args[i]), 16)?;
            }
            "-h" | "--help" => {
                println!("usage: recmic [monitor|run] [--vid HEX] [--pid HEX]");
                return Ok(());
            }
            other => bail!("unexpected argument: {other}"),
        }
        i += 1;
    }

    let info = nusb::list_devices()
        .wait()?
        .find(|d| d.vendor_id() == vid && d.product_id() == pid)
        .with_context(|| format!("no device {vid:04x}:{pid:04x} found (is the DR Series plugged in?)"))?;

    let device = info.open().wait().with_context(|| {
        format!("cannot open {vid:04x}:{pid:04x} — install linux/udev/99-recmic.rules and re-plug (see linux/README.md)")
    })?;

    // Enumerate this device's HID interfaces and their interrupt-IN endpoints.
    // IF5 (PROTO_MOUSE) is skipped on purpose: the trackball stays native.
    let mut targets: Vec<(u8, u8, u8)> = Vec::new(); // (interface, endpoint, protocol)
    for cfg in device.configurations() {
        for group in cfg.interfaces() {
            let desc = group.first_alt_setting();
            if desc.class() != HID_CLASS {
                continue;
            }
            if desc.protocol() == PROTO_MOUSE {
                continue; // leave the mouse interface to usbhid: trackball stays usable
            }
            for ep in desc.endpoints() {
                if ep.address() & EP_IN != 0
                    && ep.attributes() & XFER_TYPE_MASK == XFER_INTERRUPT
                {
                    targets.push((desc.interface_number(), ep.address(), desc.protocol()));
                }
            }
        }
    }
    if targets.is_empty() {
        bail!("device found but no HID interrupt-IN endpoints enumerated");
    }
    eprintln!("recmic: HID interfaces (if, ep, proto): {targets:?}");

    // Monitor mode prints transitions directly; run mode dispatches actions.
    let handler: Option<Arc<dyn Fn(&'static str, bool) + Send + Sync>> =
        if monitor { None } else { Some(Arc::new(run_actions())) };

    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        let _ = ctrlc::set_handler(move || stop.store(true, Ordering::Relaxed));
    }

    // Keep claimed interfaces alive; dropping them re-attaches usbhid.
    // Reader threads poll `stop` between timed reads, so releases never race
    // with pending transfers (release_interface would fail EBUSY otherwise).
    let mut claimed = Vec::new();
    let mut readers = Vec::new();
    for (ifn, ep_addr, proto) in targets {
        let iface = device.detach_and_claim_interface(ifn).wait().with_context(|| {
            format!("detach_and_claim interface {ifn} failed")
        })?;
        let endpoint = iface
            .endpoint::<Interrupt, In>(ep_addr)
            .with_context(|| format!("endpoint {ep_addr:#04x} on if{ifn}"))?;
        let mut reader = endpoint.reader(64).with_read_timeout(Duration::from_millis(500));
        claimed.push(iface);

        let handler = handler.clone();
        let stop = stop.clone();
        readers.push(thread::spawn(move || {
            let mut buf = [0u8; 128];
            let mut prev = 0u32;
            while !stop.load(Ordering::Relaxed) {
                match reader.read(&mut buf) {
                    Err(e) if e.kind() == std::io::ErrorKind::TimedOut => continue,
                    Ok(0) | Err(_) => {
                        eprintln!("recmic: if{ifn} read ended (device gone?)");
                        return;
                    }
                    Ok(n) => {
                        if proto != PROTO_PANEL {
                            if monitor {
                                eprintln!("raw if{ifn} proto{proto}: {:02x?}", &buf[..n]);
                            }
                            continue; // swallow; kernel never sees these again
                        }
                        let cur = panel_bitmap(&buf[..n]);
                        if monitor && cur != prev {
                            eprintln!("panel raw[:9]: {:02x?}", &buf[..n.min(9)]);
                        }
                        let mut changed = cur ^ prev;
                        while changed != 0 {
                            let k = changed.trailing_zeros();
                            changed &= changed - 1;
                            let pressed = cur & (1 << k) != 0;
                            if monitor {
                                println!(
                                    "{} B{} {}",
                                    label(k + 1).unwrap_or("?"),
                                    k + 1,
                                    if pressed { "PRESS" } else { "RELEASE" }
                                );
                            } else if let (Some(l), Some(h)) = (label(k + 1), handler.as_ref()) {
                                h(l, pressed);
                            }
                        }
                        prev = cur;
                    }
                }
            }
        }));
    }
    eprintln!("recmic: ready — Ctrl+C to quit (re-attaches usbhid to the mic)");

    // Readers exit within one read-timeout of the ctrlc handler setting `stop`.
    for r in readers {
        let _ = r.join();
    }
    drop(claimed); // ClaimedInterface drop re-attaches the kernel driver
    thread::sleep(Duration::from_millis(300)); // let re-attach settle
    Ok(())
}

fn trim_hex(s: &str) -> &str {
    s.strip_prefix("0x").unwrap_or(s)
}
