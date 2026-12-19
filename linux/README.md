# recmic (Linux, Rust) — port of recmic-tools

Reads the Olympus DR Series (`07b4:0256`) raw HID reports with
[`nusb`](https://crates.io/crates/nusb) and performs actions through a
`uinput` virtual keyboard/mouse, so the device itself never reaches Hyprland.

## One-time setup

```sh
sudo ./scripts/install-udev.sh $USER
# then: log out and back in once (input group), and re-plug the mic
getent group input   # should list $USER
```

The script installs `udev/99-recmic.rules`, adds you to `input`, and reloads
udev — see the script for the exact steps; don't hand-run them.

## Usage

```sh
cargo run --release -- monitor   # print parsed button PRESS/RELEASE (keys_monitor.py port)
cargo run --release -- run       # perform mapped actions (dictation.py minus ASR)
```

IF0 reports one 32-button bitmap (bytes 0-3, Button 1..32 — the descriptor
carries no report IDs). Linux-calibrated identities and `run` actions:

| Button | Physical | Action |
|---|---|---|
| B2 / B1 / B5 | slide: 播放 / 停止 / 录制 | logged only |
| **B12** | **slide spring: 快退** | push-to-talk: hold = RightAlt down, spring-back = up (drives the system dictation IME) |
| B3 | body 上翻 (REW) | Enter |
| B4 | body 下翻 (FF) | wheel down: one notch on press, repeats on hold |
| B11 | NEW | Esc |
| B13 / B14 | volume rocker | logged only |
| B15 / B16 | F1 / F2 | Ctrl+C / types `continue` |
| B20 | F3 | Ctrl+Enter |
| B23 | F4 | Backspace: one on press, then repeat after 0.4 s at ~22/s while held |
| B21 / B22 | trackball L/R | unmapped (IF5 is left to the kernel) |
| B24 | BACK (rear) | Esc |
| B25 | INSERT/OVER | wheel up (repeat on hold) |

## Notes

* IF0 (panel) and IF6 (boot keyboard) are claimed; IF5 (mouse) and the audio
  interfaces stay with the kernel, so the trackball, its buttons, the wheel
  and the mic capsule all keep working natively.
* `detach_and_claim_interface` takes the interfaces away from `usbhid` at
  open; the kernel rebinding them on reconnect is undone at each start.
* `monitor` mode needs no uinput; `run` mode fails with a hint if the uinput
  rule/group above aren't in place.
* The authoritative button table lives in
  [`docs/report_descriptor.md`](../docs/report_descriptor.md) — same buttons on
  Windows and Linux, modulo pywinusb's 1-byte report-ID prefix. Calibrate
  against your own unit with `monitor` (or `scripts/dump-hid.py`) before
  trusting `run`.

## Roadmap

* P2: config-file-driven mappings (one button→action table shared with
  `windows/dictation.py`; deferred on purpose — bindings are stable, and the
  Windows side is hard to test from Linux).
* P3: overlay port (layer-shell) and hot-plug handling (`nusb::watch_devices`).
