#!/usr/bin/env python3
"""Dump every HID report from the Olympus DR Series (07b4:0256) via hidraw.

Non-destructive: usbhid stays bound, the trackball/keys keep working normally,
no detach, no cleanup needed. Run with sudo (hidraw nodes are 0600 root).

Prints, for every report:
  + elapsed seconds, which interface, full hex payload
  + for IF0 (button panel): state deltas as Button N +/- (bits 1-32 over
    bytes 0-3), with byte0 bits shown as MODE1..8 (suspected mode/state byte)
"""
import glob, os, re, select, sys, time

T0 = time.time()

DR_ID = re.compile(r"HID_ID=[0-9A-Fa-f]+:0*7[Bb]4:0*256\b")

def find_nodes():
    nodes = []
    for h in glob.glob("/sys/class/hidraw/hidraw*"):
        try:
            ue = open(f"{h}/device/uevent").read()
        except OSError:
            continue
        if not DR_ID.search(ue):
            continue
        phys = [l for l in ue.splitlines() if l.startswith("HID_PHYS")]
        ifnum = -1
        if phys:  # ...usb-...-8.3.1/inputN  -> N is the interface number
            ifnum = int(phys[0].rsplit("input", 1)[1])
        nodes.append((ifnum, "/dev/" + os.path.basename(h)))
    return sorted(nodes)

def button_set(data, nbytes=4):
    s = set()
    for i, b in enumerate(data[:nbytes]):
        for n in range(8):
            if b >> n & 1:
                s.add(i * 8 + n + 1)
    return s

def ts():
    return f"{time.time() - T0:7.3f}"

def main():
    nodes = find_nodes()
    if not nodes:
        sys.exit("no 07b4:0256 hidraw nodes found (is the mic plugged in? try sudo)")
    fds = {}
    for ifnum, path in nodes:
        try:
            fds[os.open(path, os.O_RDONLY)] = ifnum
        except OSError as e:
            sys.exit(f"open {path} failed: {e} (need sudo?)")
    print(f"watching: {[(i, p) for i, p in nodes]} — Ctrl+C to stop", flush=True)
    prev = {}
    try:
        while True:
            rlist, _, _ = select.select(fds, [], [])
            for fd in rlist:
                try:
                    data = os.read(fd, 128)
                except OSError:
                    continue
                ifn = fds[fd]
                hx = " ".join(f"{b:02X}" for b in data)
                if ifn == 0:
                    cur = button_set(data, 4)
                    mode = {b for b in cur if b <= 8}
                    btns = cur - mode
                    pcur = prev.get(0, set())
                    pmode = {b for b in pcur if b <= 8}
                    pbtns = pcur - pmode
                    print(f"{ts()} if0 [{hx[:12]} ...]", flush=True)
                    for b in sorted(btns - pbtns):
                        print(f"    BTN{b:>2} DOWN", flush=True)
                    for b in sorted(pbtns - btns):
                        print(f"    BTN{b:>2} up  ", flush=True)
                    for b in sorted(mode - pmode):
                        print(f"    MODE{b} +     ", flush=True)
                    for b in sorted(pmode - mode):
                        print(f"    MODE{b} -     ", flush=True)
                    prev[0] = cur
                elif ifn == 5:  # mouse interface: buttons, dx, dy, wheel
                    btn = data[0] if data else 0
                    extra = f" btns={btn:02X}" if btn else ""
                    print(f"{ts()} if5 [{hx}]{extra}", flush=True)
                elif ifn == 6:  # boot keyboard: mod, reserved, 6 keycodes
                    print(f"{ts()} if6 [{hx}]", flush=True)
                else:
                    print(f"{ts()} if{ifn} [{hx}]", flush=True)
    finally:
        for fd in fds:
            os.close(fd)

main()
