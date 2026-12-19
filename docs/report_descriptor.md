# DR Series (07b4:0256) — HID Report Descriptors & Button Map

The authoritative device truth, decoded from the raw descriptors the firmware
reports (not from any OS view). Both `windows/dictation.py` and
`linux/src/main.rs` key off the **button numbers** below — they are the same
physical buttons on both platforms.

Composite device, 7 interfaces:

| IF | Class | Role | Who owns it on Linux |
|----|-------|------|----------------------|
| 0 | HID, boot proto 0 | **button panel** (the interesting one), EP2 IN `0x82`, 64 B, also a 64 B Output | `recmic` claims it |
| 1–4 | Audio | mic control + streaming | `snd-usb-audio` (never touch) |
| 5 | HID, boot proto 2 | trackball mouse: 3 buttons + X/Y/wheel, EP3 IN `0x83` | `usbhid` (left native on purpose) |
| 6 | HID, boot proto 1 | boot keyboard: modifiers + 6 keycodes, EP4 IN `0x84` | `recmic` claims it (stops key leaks) |

## IF0 report descriptor (75 bytes)

```
05 0C        Usage Page (Consumer)
09 01        Usage (Consumer Control)
A1 01        Collection (Application)
05 09          Usage Page (Button)
19 01          Usage Minimum (1)
29 20          Usage Maximum (32)
15 00          Logical Minimum (0)
25 01          Logical Maximum (1)
75 01          Report Size (1)
95 20          Report Count (32)      ← input bytes 0–3: ONE 32-button bitmap
81 02          Input (Data,Var,Abs)
05 0C          Usage Page (Consumer)
09 00          Usage (0x00, unassigned)
15 80          Logical Minimum (-128)
25 7F          Logical Maximum (127)
75 08          Report Size (8)
95 3B          Report Count (59)      ← input bytes 4–62: unassigned field
81 02          Input
15 00 25 01    Logical 0..1
09 E9          Usage (Volume Increment)
09 EA          Usage (Volume Decrement)
75 01 95 02    2 bits                 ← input byte 63 bits 0–1
81 02          Input
09 E2          Usage (Mute)
95 01          Report Count (1)       ← input byte 63 bit 2
81 06          Input
95 05 81 01    5 padding bits         ← input byte 63 bits 3–7
05 0C 09 00 15 80 25 7F 75 08 95 40   8-bit × 64 consumer field
91 02          Output (Data,Var,Abs)  ← 64-byte Output report (device control /
                                           the SET_REPORT LED experiments)
C0           End Collection
```

No `Report ID` item anywhere: the panel input report is exactly **64 bytes**,
no ID prefix at the HID level.

## Button identity (calibrated on hardware)

Button N lives at **byte `(N-1)//8`, bit `(N-1)%8`** of the raw input report
(LSB-first inside the byte). Byte 63's declared Vol±/Mute bits are not what the
panel actually uses — the volume rocker arrives as B13/B14 in the button field.

Replace byte/mask per `byte=(N-1)//8, mask=1<<((N-1)%8)`:

| Button | Byte, mask | Name | Physical control |
|---|---|---|---|
| B1 | 0, 0x01 | SLIDER_STOP | slide switch: 停止 |
| B2 | 0, 0x02 | SLIDER_PLAY | slide switch: 播放 (set while parked) |
| B3 | 0, 0x04 | REW | body rocker 上翻 |
| B4 | 0, 0x08 | FF | body rocker 下翻 |
| B5 | 0, 0x10 | SLIDER_REC | slide switch: 录制 |
| B11 | 1, 0x04 | NEW | NEW |
| B12 | 1, 0x08 | FAST_BACKWARD | slide spring detent 快退 (springs back to 播放 — ideal push-to-talk) |
| B13 | 1, 0x10 | VOL_DOWN | volume rocker − |
| B14 | 1, 0x20 | VOL_UP | volume rocker + |
| B15 | 1, 0x40 | F1 | front key F1 |
| B16 | 1, 0x80 | F2 | front key F2 |
| B20 | 2, 0x08 | F3 | front key F3 |
| B21 | 2, 0x10 | MOUSE_LEFT | trackball left click (mirrored in panel report) |
| B22 | 2, 0x20 | MOUSE_RIGHT | trackball right click (mirrored in panel report) |
| B23 | 2, 0x40 | F4 | front key F4 |
| B24 | 3, 0x01 | BACK | rear button |
| B25 | 3, 0x02 | INSERT_OVER | insert/over |

Cross-check against the Windows tuples in `dictation.py` (+1 byte shift):
NEW=(2,0x04)✓ F1=(2,0x40)✓ F2=(2,0x80)✓ F3=(3,0x08)✓ F4=(3,0x40)✓
FAST_BACKWARD=(2,0x08)✓ INSERT_OVER=(4,0x01)✓.

(The slide switch detents B1/B2/B5/B12 are linear and mutually exclusive; only
B12 is spring-loaded.)

## Windows vs Linux coordinates — the one gotcha

Both platforms see the **same buttons**; only the array indexing differs:
pywinusb prepends a report-ID byte (always `0x00` here, since the descriptor
declares no IDs).

```
Windows byte index  =  Linux byte index + 1        (bit mask unchanged)
```

So `dictation.py`'s hardcoded tuples are the +1-shifted view of the table
above — e.g. `FAST_BACKWARD = (2, 0x08)` = Linux byte 1 bit 3 = **B12**,
`INSERT_OVER = (4, 0x01)` = Linux byte 3 bit 0 = **B25**. The Windows
calibration and the Linux calibration agree exactly.

## Re-deriving it

```sh
# raw descriptors (interfaces must be bound to usbhid; linux/src/main.rs
# detaches IF0/IF6 while running):
echo 3-8.3.1 | sudo tee /sys/bus/usb/drivers/usb/unbind     # path = your port
echo 3-8.3.1 | sudo tee /sys/bus/usb/drivers/usb/bind
cat /sys/bus/hid/devices/0003:07B4:0256.*/report_descriptor | od -A d -t x1

# live button events → BTN numbers (Linux):
python3 linux/scripts/dump-hid.py

# live raw reports (Windows):
python windows\read_media_keys.py
```
