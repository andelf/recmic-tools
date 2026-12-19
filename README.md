# OLYMPUS DR Series HID Tools

[简体中文](README.zh-CN.md) | English

This repository contains practical tools and reverse-engineering scripts for an OLYMPUS DR Series USB/HID device — on Windows and on Linux.

## Repository Layout

Two tool trees, plus research and a shared service:

```
docs/      research material — report-descriptor decode, button map, protocol
           notes, analysis scripts, USB captures
windows/   the Windows tool (Python): dictation runtime, HID readers, overlay,
           setup helper, `.venv` lives here too
linux/     the Linux tool (Rust): `recmic` — raw HID via nusb, actions via
           uinput; see linux/README.md
asr/       the shared ASR backend (HTTP gateway + GPU-box server). Not
           Windows-specific: remote_server.py runs on a Linux box
```

All Windows commands below assume `cd windows` first; the Linux tool is built
from `linux/`.

## What Is Stable Now

Primary workflow on Windows (`windows/`):

- `dictation.py`
  - Main dictation runtime (`sherpa-onnx` + SenseVoice, routed through the ASR gateway).
  - Hold `FAST_BACKWARD` to start recording, release to run ASR and type text.
  - Shows a floating on-screen indicator while recording (see below).
- `overlay.py`
  - The always-on-top translucent "pill" that visualises the microphone level.
  - Standalone tkinter + ctypes; the one dependency is numpy (SDF rasterising).
- `asr/` (top level — shared, not Windows-specific)
  - HTTP ASR service. Prefers Qwen3-ASR on the GPU box (`<gpu-box-ip>`),
    falls back to local SenseVoice when that host is unreachable.
  - See `asr/README.md` (in Chinese) for the API and tuning knobs.
- `read_media_keys.py`
  - Real-time HID reader and bitmask parser; the calibration runner.
  - Button identity itself: `docs/report_descriptor.md`.
- `keys_monitor.py`
  - Human-readable state transitions for key validation.
- `print_current_state.py`
  - Raw HID snapshot/debug output.
- `create_dictation_shortcut.py`
  - One-command setup helper (`.venv`, dependencies, desktop shortcut).
- `dev/`
  - Developer-only helpers, not needed to use the tool.
  - `overlay_demo.py`: drives the indicator with a synthetic envelope (no mic/HID).
  - `test_visual.py`: renders each indicator state at fixed levels and saves crops.
  - `test_live.py`: real microphone → indicator, still no HID device needed.
  - `shot.py`: tiny ctypes screen grabber (writes 24-bit BMP, no Pillow).

## Key Actions

Buttons are identified by the 32-button bitmap documented in
[`docs/report_descriptor.md`](docs/report_descriptor.md) — the Windows and
Linux tools refer to the very same physical buttons (Windows byte indexes are
just shifted by pywinusb's 1-byte report-ID prefix).

The per-platform action tables live next to the code that implements them:

- Windows: `windows/dictation.py` module docstring (constants at `FAST_BACKWARD`…).
- Linux: `linux/README.md` binding table (implemented in `linux/src/main.rs`).

Where they differ: dictation itself (Windows runs the in-process ASR pipeline
on `FAST_BACKWARD`; Linux just pushes RightAlt for the system dictation IME),
the scroll wheels (Windows fires one 4-notch scroll per press; Linux does one
notch on press and repeats while held), and `BACK`→Esc (Linux only). The rest
(NEW/Esc, F1/Ctrl+C, F2/type, F3/Ctrl+Enter, F4/hold-repeat Backspace,
REW/Enter) matches.

**Config-driven mappings** are deliberately not implemented yet: the bindings
above are stable, and a shared config file would need Windows-side changes I
cannot test from Linux. The shape of it (key by button number; per-platform
byte offset — the coordinate note in `docs/report_descriptor.md` is the
groundwork) waits in Roadmap P2 of `linux/README.md`.

## Current Device / Protocol Findings

- Target device: `VID:PID = 07B4:0256`.
- Input state comes from HID interrupt IN reports.
- `INSERT_OVER` transitions correlate with host HID `SET_REPORT(Output)` on `EP0`.
- Observed LED-related control pattern:
  - `bmRequestType=0x21`
  - `bRequest=0x09`
  - `wValue=0x0200`
  - `wIndex=0x0000`
  - `wLength=64`
- Replaying candidate 64-byte output reports still does not reproduce LED behavior reliably; device/session context is likely missing.

## Environment

Windows:

- OS: Windows, Python 3.12
- Local `.venv` — created under `windows/` by `create_dictation_shortcut.py`,
  activate it (`.venv\Scripts\activate`) before running anything

Dependencies are listed in `windows/requirements.txt`.

```powershell
python -m pip install -r .\requirements.txt
```

Linux: Rust stable + a one-time udev setup; the tool and its binding table
are documented in `linux/README.md`.

Main packages:

- `pywinusb`
- `sherpa-onnx`
- `sounddevice`
- `numpy`
- `pynput`
- `fastapi` / `uvicorn` / `python-multipart` / `soundfile` (ASR gateway)

## On-Screen Recording Indicator

Holding `FAST_BACKWARD` pops a translucent pill near the bottom-centre of the
monitor that hosts the foreground window — not the one under the cursor — so it
appears wherever you are actually typing, and there is always visible feedback
that dictation is armed.

| State | Appearance |
| --- | --- |
| listening | White bars bounce with the live microphone level; a faint breathing motion even in silence proves it is listening |
| transcribing | Bars turn blue and a wave travels left→right |
| done | Bars flash green, then fade out (~0.55 s) |
| no speech | Bars collapse to grey dots, then fade out (~0.40 s) |

Implementation details worth knowing before you touch it:

- The window is `overrideredirect` + always-on-top, but **not** clipped with a
  window region — regions are binary and Windows never anti-aliases them, which
  left visible stair-steps on the rounded ends. The pixels instead come from a
  32-bit premultiplied ARGB DIB pushed with `UpdateLayeredWindow`, so the rim has
  a real 8-bit alpha ramp (softened further by `EDGE_FEATHER`).
- `WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` make it click-through,
  focus-free and absent from the taskbar / Alt-Tab, so it never disturbs typing.
- Topmost is re-asserted once per second, which survives most full-screen apps.
- DPI awareness is set at import time; anything created before that freezes the
  process's scaling mode and the pill comes out blurry.
- The pill is rasterised from a rounded-box signed distance field, so edge
  softness is one number: `EDGE_FEATHER` in `overlay.py` (1.0 = plain AA,
  4.0 = current soft rim). The window is padded by `PAD` px so the falloff is
  not clipped away at the window bounds.
- `AudioCapture.level` blends an absolute dBFS curve with a slow-decaying peak,
  so the bars look right on both quiet and hot microphones.

Preview it without the hardware attached:

```powershell
python .\dev\overlay_demo.py 6   # 6 s of synthetic "speech", then transcribing/done
```

Debug switches on the runtime itself:

```powershell
python .\dictation.py --dry-run              # print the transcript, never type it
python .\dictation.py --dry-run --simulate 4 # synthesise one 4 s press/release cycle
```

## Audio Input

Recording is pinned to the recorder's own USB interface rather than to whatever
Windows currently calls the default:

```powershell
python .\dictation.py                             # first input matching "Microphone Contr"
python .\dictation.py --device default            # follow the Windows default instead
python .\dictation.py --device 2                  # or an explicit PortAudio index
python .\dictation.py --device "High Definition"  # or a name substring
```

A missing recorder is an error, not a silent fallback. Falling back would keep
dictation "working" while capturing the laptop microphone, and the garbled
transcripts would look like an ASR problem. On startup the app prints the
resolved device, its host API and the gain in effect.

Two hardware facts worth knowing:

- The device is **44.1 kHz only**. 16 kHz works through MME because PortAudio
  resamples for us; WASAPI rejects 16 kHz outright. `pick_input_device()` probes
  each host API with `check_input_settings()` and prefers one that really opens.
- Speech sits near **-50 dBFS** — enough for SenseVoice, thin for wake-word
  detection. `--gain 4` lifts it. Gain is applied before the level meter, so the
  bars, the dBFS report and the audio sent to ASR all agree. Every session logs
  its peak and suggests a higher gain if speech still lands below -45 dBFS.

## Quick Start

Create environment + install deps + desktop shortcut:

```powershell
python .\create_dictation_shortcut.py
.\.venv\Scripts\activate        # every command below expects the venv
```

Monitor HID reports:

```powershell
python .\read_media_keys.py
```

Run readable key monitor:

```powershell
python .\keys_monitor.py
```

Start dictation runtime:

```powershell
python .\dictation.py
```

## ASR Service (HTTP, remote-first)

The recognition backend is now reachable over HTTP so other tools can use it too.

```powershell
.\start_asr_gateway.bat                                  # from windows/; gateway on 127.0.0.1:8799
.\windows\.venv\Scripts\python.exe .\asr\smoke_test.py   # from repo root; verify both engines
```

```bash
curl -F "file=@sample.wav" http://127.0.0.1:8799/asr
```

Routing: `POST /asr` tries Qwen3-ASR on `<gpu-box-ip>:8790` first (RTX 5080),
and falls back to in-process SenseVoice int8 when the host is down. A circuit
breaker stops the gateway from re-paying the connect timeout on every request
while the remote is unreachable. Responses carry `engine` and `fallback` so
callers can tell which one ran.

`dictation.py --local` bypasses the gateway; with no flag it uses the gateway by
default and still falls back to a local model if the gateway itself is down.

**The gateway runs on a worker thread of `dictation.py` itself** — no child
process, no scheduled task, no registry entry, no service registration. If the
dictation app is running, its gateway is running; when it exits, the port is
released with it. Nothing survives deleting this folder.

On startup the app probes `http://127.0.0.1:8799/health`. If nothing answers it
imports `asr.gateway:app` and serves it with uvicorn on an `asr-gateway`
thread (about 0.5 s to first response; the SenseVoice fallback warms up in the
background afterwards). If *another* process already serves that port, it is
reused and left untouched on exit.

Two useful consequences of sharing one process:

- Because the gateway's SenseVoice instance is reachable directly, the client
  borrows it instead of loading a second copy of the weights.
- The "gateway unreachable" path becomes nearly unreachable, so a missed key
  press cannot silently degrade to CPU-only recognition without a log line.

A 16 ms UI loop keeps a 16.0 ms median frame gap while SenseVoice decodes
(worst frame 29 ms — one skipped frame), and the 1.5 s model load never blocks
it past 32 ms, because sherpa-onnx releases the GIL inside `decode_stream`.
The trade-off: an interpreter-level crash in the gateway now takes the app with
it. That is fine for a personal tool where both halves die on the same Ctrl+C.

```powershell
python .\dictation.py --no-gateway-autostart   # probe but never spawn
```

## ASR Model Setup

Download and extract SenseVoice into the default `--model-dir`
(`~/.local/share/picc/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17`),
or point `--model-dir` at an existing copy:

```
https://github.com/k2-fsa/sherpa-onnx/releases/tag/asr-models
sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17.tar.bz2
```

Covers Chinese, English, Japanese, Korean and Cantonese with automatic language
detection and inverse text normalisation (ITN).

## Linux Port (`linux/`, Rust)

Single binary `recmic`: claims the panel (IF0) and boot-keyboard (IF6) HID
interfaces away from `usbhid` with [`nusb`](https://crates.io/crates/nusb),
decodes the 32-button bitmap, and performs its button actions (table in
`linux/README.md`) through a `uinput` virtual device. The trackball (IF5) and the audio interfaces stay
with the kernel, so scrolling and the mic capsule keep working natively.

```sh
cd linux
sudo ./scripts/install-udev.sh $USER     # one-time uaccess + uinput rules
cargo build --release
./target/release/recmic monitor          # press keys, see BTN numbers
./target/release/recmic run              # mapped actions live
```

Rootless once the udev rules + `input` group are in effect (logout + re-plug);
prepend `sudo` only before that.
```

`monitor` is the calibration tool (port of `keys_monitor.py`); `run` replaces
`dictation.py` minus the in-process ASR — dictation itself is delegated to the
system's voice-input IME via the RightAlt push-to-talk on the spring detent.
Setup details, the binding table and troubleshooting: `linux/README.md`.

## Notes

- Research material (protocol notes, analysis scripts, captures) lives under `docs/`.
- `logs/` and `*.bmp` are runtime artefacts and screen captures; both are
  gitignored.
- Scratch scripts can be cleaned up later if you want a stricter production-only repository layout.

## License

[MIT](LICENSE) © 2026 Andelf.

The MIT terms cover this repository's own code. Two things sit outside it:

**Models.** ASR weights are downloaded separately and keep their upstream
licenses — SenseVoice under FunASR's terms, Qwen3-ASR under Alibaba's. Check
those before redistributing or using them commercially.

**Dependencies.** Pulled in at install time, each under its own license:
`sherpa-onnx` (Apache-2.0), `fastapi` (MIT), `python-multipart` (Apache-2.0),
`uvicorn` / `numpy` / `soundfile` (BSD-3-Clause), `sounddevice` (MIT),
`pywinusb` (BSD), `pynput` (LGPLv3 — imported at runtime, never modified).

The USB captures and protocol analysis under `docs/` are original work
derived from observing a device you own; they are provided for interoperability
and are covered by the same MIT terms.
