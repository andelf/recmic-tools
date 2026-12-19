//! recmic — Linux port of the Olympus DR-Series (07b4:0256) HID tools.
//!
//! Reads raw HID interrupt reports from the device's custom (boot protocol 0),
//! mouse (2) and boot-keyboard (1) HID interfaces via nusb, detaching the
//! kernel drivers so the device's keys/wheel do not propagate to the desktop,
//! and replays mapped button actions through a uinput virtual keyboard/mouse.
//!
//! Modes:
//!   recmic monitor   parse + print button transitions (port of keys_monitor.py)
//!   recmic run       perform configured actions (dictation.py minus the ASR hook)
use anyhow::{bail, Context, Result};
use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, EventType, InputEvent, KeyCode, RelativeAxisCode};
use nusb::transfer::{In, Interrupt};
use nusb::MaybeFuture;
use std::collections::BTreeSet;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const DEFAULT_VID: u16 = 0x07b4;
const DEFAULT_PID: u16 = 0x0256;

/// One active button bit: (byte index within the report, bit mask).
/// Byte 0 is the report id; state lives in bytes 1..=4.
/// Mirrors `BITMAP_HINTS` in read_media_keys.py (calibrated 2026-04-22).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Bit(u8, u8);

/// IF0's report descriptor declares no report IDs; the first 4 bytes are one
/// 32-button bitmap (Button 1..32, LSB first). Names below are the physical
/// identities, calibrated on Linux via hidraw dumps on 2026-12-19. The old
/// Windows/pywinusb table in read_media_keys.py used a different bit layout
/// for some keys — this table is authoritative for the Linux raw stream.
fn label(b: Bit) -> &'static str {
    let n = b.0 as u32 * 8 + b.1.trailing_zeros() + 1;
    match n {
        1 => "SLIDER_STOP",          // slide detent: 停止
        2 => "SLIDER_PLAY",          // slide detent: 播放 (default; constant bit)
        3 => "REW",                  // body button
        4 => "FF",                   // body button
        5 => "SLIDER_REC",           // slide detent: 录制
        11 => "NEW",
        12 => "FAST_BACKWARD",       // slide spring detent 快退: hold, springs back to 播放
        13 => "VOL_DOWN",            // rocker (if5 also mirrors it as mouse btn1)
        14 => "VOL_UP",              // rocker (if5 mirrors as mouse btn2)
        15 => "F1",
        16 => "F2",
        20 => "F3",
        21 => "MOUSE_LEFT",          // left of the arch wheel (if5 also reports it)
        22 => "MOUSE_RIGHT",         // right of the arch wheel
        23 => "F4",
        24 => "BACK",                // rear key
        25 => "INSERT_OVER",
        _ => "UNKNOWN",
    }
}

fn active_bits(report: &[u8]) -> BTreeSet<Bit> {
    let mut out = BTreeSet::new();
    for (i, &byte) in report.iter().enumerate().take(8) {
        if byte == 0 {
            continue;
        }
        for n in 0..8 {
            let mask = 1u8 << n;
            if byte & mask != 0 {
                out.insert(Bit(i as u8, mask));
            }
        }
    }
    out
}

/// Virtual keyboard+mouse emitted through uinput.
struct Out {
    dev: Mutex<VirtualDevice>,
}

impl Out {
    fn new() -> Result<Self> {
        let keys: AttributeSet<KeyCode> = [
            KeyCode::KEY_ESC,
            KeyCode::KEY_ENTER,
            KeyCode::KEY_BACKSPACE,
            KeyCode::KEY_LEFTCTRL,
            KeyCode::KEY_LEFTSHIFT,
            KeyCode::KEY_A,
            KeyCode::KEY_B,
            KeyCode::KEY_C,
            KeyCode::KEY_D,
            KeyCode::KEY_E,
            KeyCode::KEY_F,
            KeyCode::KEY_G,
            KeyCode::KEY_H,
            KeyCode::KEY_I,
            KeyCode::KEY_J,
            KeyCode::KEY_K,
            KeyCode::KEY_L,
            KeyCode::KEY_M,
            KeyCode::KEY_N,
            KeyCode::KEY_O,
            KeyCode::KEY_P,
            KeyCode::KEY_Q,
            KeyCode::KEY_R,
            KeyCode::KEY_S,
            KeyCode::KEY_T,
            KeyCode::KEY_U,
            KeyCode::KEY_V,
            KeyCode::KEY_W,
            KeyCode::KEY_X,
            KeyCode::KEY_Y,
            KeyCode::KEY_Z,
            KeyCode::KEY_SPACE,
            KeyCode::KEY_RIGHTALT,
        ]
        .into_iter()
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
                Some((code, shift)) if shift => self.combo(&[KeyCode::KEY_LEFTSHIFT], code),
                Some((code, _)) => {
                    self.key(code, 1);
                    self.key(code, 0);
                }
                None => eprintln!("recmic: no keymap entry for {ch:?}, skipped"),
            }
            thread::sleep(Duration::from_millis(3));
        }
    }
}

/// Minimal US-layout map for the strings this tool types.
fn char_key(ch: char) -> Option<(KeyCode, bool)> {
    let code = match ch.to_ascii_uppercase() {
        'A' => KeyCode::KEY_A,
        'B' => KeyCode::KEY_B,
        'C' => KeyCode::KEY_C,
        'D' => KeyCode::KEY_D,
        'E' => KeyCode::KEY_E,
        'F' => KeyCode::KEY_F,
        'G' => KeyCode::KEY_G,
        'H' => KeyCode::KEY_H,
        'I' => KeyCode::KEY_I,
        'J' => KeyCode::KEY_J,
        'K' => KeyCode::KEY_K,
        'L' => KeyCode::KEY_L,
        'M' => KeyCode::KEY_M,
        'N' => KeyCode::KEY_N,
        'O' => KeyCode::KEY_O,
        'P' => KeyCode::KEY_P,
        'Q' => KeyCode::KEY_Q,
        'R' => KeyCode::KEY_R,
        'S' => KeyCode::KEY_S,
        'T' => KeyCode::KEY_T,
        'U' => KeyCode::KEY_U,
        'V' => KeyCode::KEY_V,
        'W' => KeyCode::KEY_W,
        'X' => KeyCode::KEY_X,
        'Y' => KeyCode::KEY_Y,
        'Z' => KeyCode::KEY_Z,
        ' ' => KeyCode::KEY_SPACE,
        _ => return None,
    };
    Some((code, ch.is_ascii_uppercase()))
}

/// Hold-to-repeat driver (F4 backspace, FF/INSERT_OVER wheel).
struct Repeater {
    stop: Arc<AtomicBool>,
}

fn start_repeat<F>(name: &'static str, initial: Duration, period: Duration, mut tick: F) -> Repeater
where
    F: FnMut() + Send + 'static,
{
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    thread::spawn(move || {
        tick(); // first action fires immediately: a quick tap still counts
        thread::sleep(initial);
        while !flag.load(Ordering::Relaxed) {
            tick();
            thread::sleep(period);
        }
    });
    eprintln!("recmic: {name} repeat started");
    Repeater { stop }
}

fn stop_repeat(slot: &mut Option<Repeater>) {
    if let Some(r) = slot.take() {
        r.stop.store(true, Ordering::Relaxed);
    }
}

/// dictation.py key actions, minus the ASR pipeline (see FAST_BACKWARD TODO).
fn run_actions() -> impl Fn(&'static str, bool) + Send + Sync + 'static {
    let out = Arc::new(
        Out::new().expect("uinput unavailable in run mode; use `recmic monitor` to only observe"),
    );
    let f4 = Arc::new(Mutex::new(None::<Repeater>));
    let ff = Arc::new(Mutex::new(None::<Repeater>));
    let iover = Arc::new(Mutex::new(None::<Repeater>));

    move |name: &'static str, pressed: bool| {
        let o = &*out;
        match (name, pressed) {
            ("NEW", true) | ("BACK", true) => o.combo(&[], KeyCode::KEY_ESC),
            ("F1", true) => o.combo(&[KeyCode::KEY_LEFTCTRL], KeyCode::KEY_C),
            ("F2", true) => o.type_text("continue"),
            ("F3", true) => o.combo(&[KeyCode::KEY_LEFTCTRL], KeyCode::KEY_ENTER),
            ("REW", true) => o.combo(&[], KeyCode::KEY_ENTER),
            ("F4", true) => {
                let f = f4.clone();
                let oo = out.clone();
                *f.lock().unwrap() = Some(start_repeat(
                    "F4/backspace",
                    Duration::from_millis(400),
                    Duration::from_millis(1000 / 22),
                    move || {
                        oo.key(KeyCode::KEY_BACKSPACE, 1);
                        oo.key(KeyCode::KEY_BACKSPACE, 0);
                    },
                ));
            }
            ("F4", false) => stop_repeat(&mut f4.lock().unwrap()),
            ("FF", true) => {
                let f = ff.clone();
                let oo = out.clone();
                *f.lock().unwrap() = Some(start_repeat(
                    "FF/wheel-down",
                    Duration::from_millis(300),
                    Duration::from_millis(80),
                    move || oo.wheel(-1),
                ));
            }
            ("FF", false) => stop_repeat(&mut ff.lock().unwrap()),
            ("INSERT_OVER", true) => {
                let f = iover.clone();
                let oo = out.clone();
                *f.lock().unwrap() = Some(start_repeat(
                    "INSERT_OVER/wheel-up",
                    Duration::from_millis(300),
                    Duration::from_millis(80),
                    move || oo.wheel(1),
                ));
            }
            ("INSERT_OVER", false) => stop_repeat(&mut iover.lock().unwrap()),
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
    let mut mode = String::from("run");
    let mut vid = DEFAULT_VID;
    let mut pid = DEFAULT_PID;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "monitor" | "run" => mode = args[i].clone(),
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
    let monitor = mode == "monitor";

    let info = nusb::list_devices()
        .wait()?
        .find(|d| d.vendor_id() == vid && d.product_id() == pid)
        .with_context(|| format!("no device {vid:04x}:{pid:04x} found (is the DR Series plugged in?)"))?;

    let device = info.open().wait().with_context(|| {
        format!("cannot open {vid:04x}:{pid:04x} — install linux/udev/99-recmic.rules and re-plug (see linux/README.md)")
    })?;

    // Enumerate this device's HID interfaces and their interrupt-IN endpoints,
    // keyed by boot protocol: 0 = the Olympus button panel, 1 = keyboard, 2 = mouse.
    let mut targets: Vec<(u8, u8, u8)> = Vec::new(); // (interface, endpoint, protocol)
    for cfg in device.configurations() {
        for group in cfg.interfaces() {
            let desc = group.first_alt_setting();
            if desc.class() != 3 {
                continue; // not HID
            }
            for ep in desc.endpoints() {
                if desc.protocol() == 2 {
                    continue; // leave the mouse interface to usbhid: trackball stays usable
                }
                if ep.address() & 0x80 != 0 && ep.attributes() & 0x03 == 3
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

    let handler: Arc<dyn Fn(&'static str, bool) + Send + Sync> = if monitor {
        Arc::new(|name: &'static str, pressed: bool| {
            println!("{name} {}", if pressed { "PRESS" } else { "RELEASE" })
        })
    } else {
        Arc::new(run_actions())
    };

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
            let mut prev: BTreeSet<Bit> = BTreeSet::new();
            while !stop.load(Ordering::Relaxed) {
                match reader.read(&mut buf) {
                    Err(e) if e.kind() == std::io::ErrorKind::TimedOut => continue,
                    Ok(0) | Err(_) => {
                        eprintln!("recmic: if{ifn} read ended (device gone?)");
                        return;
                    }
                    Ok(n) => {
                        if proto != 0 {
                            if monitor {
                                eprintln!("raw if{ifn} proto{proto}: {:02x?}", &buf[..n]);
                            }
                            continue; // swallow; kernel never sees these again
                        }
                        let cur = active_bits(&buf[..n]);
                        if monitor && (cur != prev) {
                            eprintln!("panel raw[:9]: {:02x?}", &buf[..n.min(9)]);
                        }
                        for b in cur.difference(&prev) {
                            if monitor {
                                println!("{} byte{},0x{:02X} PRESS", label(*b), b.0, b.1);
                            } else if label(*b) != "UNKNOWN" {
                                handler(label(*b), true);
                            }
                        }
                        for b in prev.difference(&cur) {
                            if monitor {
                                println!("{} byte{},0x{:02X} RELEASE", label(*b), b.0, b.1);
                            } else if label(*b) != "UNKNOWN" {
                                handler(label(*b), false);
                            }
                        }
                        prev = cur;
                    }
                }
            }
        }));
    }
    eprintln!("recmic: ready — Ctrl+C to quit (re-attaches usbhid to the mic)");

    while !stop.load(Ordering::Relaxed) {
        thread::park_timeout(Duration::from_millis(200));
    }
    eprintln!("recmic: stopping; joining readers, then releasing interfaces");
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
