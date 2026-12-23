#!/usr/bin/env python3
"""Virtual Steam Controller 2 ("Triton") for testing the mod in the running game.

Creates a real /dev/hidrawN device through Linux /dev/uhid (VID 0x28DE, PID 0x1302) and
streams touchpad and back paddle state reports (Report ID 0x42) to it, which the mod reads under
Proton like those of a wired controller. See "Testing Without a Controller" in ARCHITECTURE.md.

Commands (X and Y run from -1.0 to 1.0, right and down positive; SIDE is left or right):
  idle[:MS]                         lift both thumbs, for 200 ms by default
  hover:SIDE:X:Y:MS[:PRESSURE]      rest a thumb on one pad
  click:SIDE:X:Y:MS[:PRESSURE]      touch, press for MS, release, lift
  dual:LEFT_X:LEFT_Y:RIGHT_X:RIGHT_Y:MS
                                    rest a thumb on each pad
  sweep:SIDE:X0:Y0:X1:Y1:MS         slide a thumb in a straight line
  paddle:PADDLE:down|up             hold or release a back paddle: l4, l5, r4 or r5

A thumb left on a pad by hover, dual or sweep stays there until the next command for the pads.
A paddle stays down while other commands play, until it is released or the script ends.
PRESSURE defaults to 0.12 for hover and 0.45 for click. With the mod's default settings a touch
acts above 0.20, and above 0.40 it fully charges a spell that can be charged. Stay clear of the
exact limits, because reports round the value. A click acts at any pressure, so use hover to test
the limits.

Examples:
  # Wait for the mod to find the controller, preview the right wheel's top item, then press it:
  scripts/triton_uhid_sim.py idle:3000 hover:right:0:-0.8:600 click:right:0:-0.8:250 idle:500

  # Hold R5, the default sprint paddle of Split Sprint, for 5 seconds:
  scripts/triton_uhid_sim.py idle:3000 paddle:r5:down idle:5000 paddle:r5:up

  # Read commands from stdin, one per line, until "quit" or end of input:
  scripts/triton_uhid_sim.py --stdin
"""

from __future__ import annotations

import argparse
import glob
import os
import select
import signal
import struct
import sys
import threading
import time
from collections.abc import Iterable
from dataclasses import dataclass

# Linux <linux/uhid.h> constants
UHID_DESTROY = 1
UHID_GET_REPORT = 9
UHID_GET_REPORT_REPLY = 10
UHID_CREATE2 = 11
UHID_INPUT2 = 12
UHID_SET_REPORT = 13
UHID_SET_REPORT_REPLY = 14
HID_MAX_DESCRIPTOR_SIZE = 4096
UHID_DATA_MAX = 4096
UHID_EVENT_SIZE = 4376

BUS_VIRTUAL = 0x0006
VALVE_VID = 0x28DE
TRITON_WIRED_PID = 0x1302

# Triton button bitmask flags (match crates/core/src/triton.rs)
TRITON_RIGHT_TOUCHPAD_TOUCH = 0x0020_0000
TRITON_RIGHT_TOUCHPAD_CLICK = 0x0040_0000
TRITON_LEFT_TOUCHPAD_TOUCH = 0x0200_0000
TRITON_LEFT_TOUCHPAD_CLICK = 0x0400_0000
TRITON_PADDLES = {
    "l4": 0x0002_0000,
    "l5": 0x0004_0000,
    "r4": 0x0000_0080,
    "r5": 0x0000_0100,
}

# Vendor-defined (0xFF00) HID descriptor:
# - Report ID 0x42: 53 data bytes (54 bytes total with Report ID)
# - Report ID 0x01: 63-byte feature report (answers Steam's MaintainTritonState requests)
TRITON_SIM_RDESC = bytes(
    [
        0x06, 0x00, 0xFF,  # Usage Page (Vendor Defined 0xFF00)
        0x09, 0x01,        # Usage (0x01)
        0xA1, 0x01,        # Collection (Application)
        0x85, 0x42,        #   Report ID (0x42)
        0x09, 0x01,        #   Usage (0x01)
        0x15, 0x00,        #   Logical Minimum (0)
        0x26, 0xFF, 0x00,  #   Logical Maximum (255)
        0x75, 0x08,        #   Report Size (8)
        0x95, 0x35,        #   Report Count (53) -> 54 bytes total
        0x81, 0x02,        #   Input (Data, Var, Abs)
        0x85, 0x01,        #   Report ID (0x01)
        0x09, 0x02,        #   Usage (0x02)
        0x75, 0x08,        #   Report Size (8)
        0x95, 0x3F,        #   Report Count (63) -> 64 bytes total
        0xB1, 0x02,        #   Feature (Data, Var, Abs)
        0xC0,              # End Collection
    ]
)

# Made-up identity: nothing here comes from a real controller.
SIM_NAME = "Valve Software Steam Controller (E2E Sim)"
SIM_PHYS = "uhid-er-sc-sim/input2"
SIM_UNIQ = "er-sc-e2e-0"

HIDRAW_TIMEOUT = 3.0  # seconds

HOVER_PRESSURE = 0.12
SWEEP_PRESSURE = 0.14
CLICK_PRESSURE = 0.45

# How long a state that a command passes through lasts, in seconds. Reports are 8 ms apart, and
# a shorter state may never be sent.
BRIEF = 0.05


@dataclass(frozen=True)
class PadInput:
    touched: bool = False
    clicked: bool = False
    x: float = 0.0  # screen-space [-1.0, 1.0], right positive
    y: float = 0.0  # screen-space [-1.0, 1.0], down positive
    pressure: float = 0.0  # the mod's scale: 1.0 is a raw 32768


LIFTED = PadInput()

# Left pad, right pad, and how many seconds to hold them.
PadStep = tuple[PadInput, PadInput, float]


@dataclass(frozen=True)
class PaddleStep:
    paddle: str  # a key of TRITON_PADDLES
    down: bool


Step = PadStep | PaddleStep


def clamp(val: float, lo: float, hi: float) -> float:
    return max(lo, min(hi, val))


def encode_triton_0x42(
    seq: int, left: PadInput, right: PadInput, paddles: Iterable[str] = ()
) -> bytes:
    """Builds a 54-byte Triton 0x42 input report matching SDL3's TritonMTUFull_t."""
    buttons = 0
    for paddle in paddles:
        buttons |= TRITON_PADDLES[paddle]
    if left.touched:
        buttons |= TRITON_LEFT_TOUCHPAD_TOUCH
    if left.clicked:
        buttons |= TRITON_LEFT_TOUCHPAD_CLICK
    if right.touched:
        buttons |= TRITON_RIGHT_TOUCHPAD_TOUCH
    if right.clicked:
        buttons |= TRITON_RIGHT_TOUCHPAD_CLICK

    def pad(sample: PadInput) -> bytes:
        # Hardware pad coordinates are Y-up; screen space is Y-down.
        x = round(clamp(sample.x, -1.0, 1.0) * 32767.0)
        y = round(clamp(-sample.y, -1.0, 1.0) * 32767.0)
        pressure = min(round(clamp(sample.pressure, 0.0, 2.0) * 32768.0), 0xFFFF)
        return struct.pack("<hhH", x, y, pressure)

    # 1 report_id + 1 seq + 4 buttons + 12 triggers/sticks + 6 left pad + 6 right pad + 24 IMU = 54
    header = struct.pack("<BBI", 0x42, seq & 0xFF, buttons)
    return header + bytes(12) + pad(left) + pad(right) + bytes(24)


def create_event() -> bytes:
    """The UHID_CREATE2 event that makes the kernel create the device."""
    return struct.pack(
        f"<I128s64s64sHHIIII{HID_MAX_DESCRIPTOR_SIZE}s",
        UHID_CREATE2,
        SIM_NAME.encode("ascii"),
        SIM_PHYS.encode("ascii"),
        SIM_UNIQ.encode("ascii"),
        len(TRITON_SIM_RDESC),
        BUS_VIRTUAL,
        VALVE_VID,
        TRITON_WIRED_PID,
        0,  # version
        0,  # country
        TRITON_SIM_RDESC,
    )


def input_event(report: bytes) -> bytes:
    """The UHID_INPUT2 event that delivers one input report."""
    return struct.pack(f"<IH{UHID_DATA_MAX}s", UHID_INPUT2, len(report), report)


def reply_to(event: bytes) -> bytes | None:
    """Answers the kernel's feature-report requests; every other event needs no reply."""
    if len(event) < 10:
        return None
    ev_type, req_id, rnum = struct.unpack_from("<IIB", event)
    if ev_type == UHID_GET_REPORT:
        data = bytes([rnum]) + bytes(63)
        return struct.pack(
            f"<IIHH{UHID_DATA_MAX}s", UHID_GET_REPORT_REPLY, req_id, 0, len(data), data
        )
    if ev_type == UHID_SET_REPORT:
        return struct.pack("<IIH", UHID_SET_REPORT_REPLY, req_id, 0)
    return None


class VirtualTriton:
    def __init__(self, uhid_fd: int, rate_hz: float = 125.0) -> None:
        self.fd = uhid_fd
        self.rate_hz = rate_hz
        self.seq = 0
        self.stop_event = threading.Event()
        self.lock = threading.Lock()
        self.left = LIFTED
        self.right = LIFTED
        self.paddles: set[str] = set()
        self._threads = [
            threading.Thread(target=self._handle_kernel_events, daemon=True),
            threading.Thread(target=self._stream_loop, daemon=True),
        ]

    def start(self) -> str | None:
        """Creates the device and starts streaming; returns its /dev/hidrawN path, or None if
        that never became readable."""
        os.write(self.fd, create_event())
        event_thread, stream_thread = self._threads
        event_thread.start()

        # Wait briefly for udev to create /dev/hidrawN and grant access to it.
        hidraw_path = None
        deadline = time.monotonic() + HIDRAW_TIMEOUT
        while time.monotonic() < deadline:
            found = self._find_hidraw()
            if found and os.access(found, os.R_OK):
                hidraw_path = found
                break
            time.sleep(0.05)

        stream_thread.start()
        return hidraw_path

    def _find_hidraw(self) -> str | None:
        for uevent_path in sorted(glob.glob("/sys/class/hidraw/hidraw*/device/uevent")):
            try:
                with open(uevent_path, encoding="utf-8", errors="ignore") as uevent:
                    text = uevent.read()
            except OSError:
                continue
            if f"HID_PHYS={SIM_PHYS}" in text:
                return f"/dev/{uevent_path.split('/')[4]}"
        return None

    def _handle_kernel_events(self) -> None:
        while not self.stop_event.is_set():
            ready, _, _ = select.select([self.fd], [], [], 0.1)
            if not ready:
                continue
            reply = reply_to(os.read(self.fd, UHID_EVENT_SIZE))
            if reply is not None:
                os.write(self.fd, reply)

    def _stream_loop(self) -> None:
        while not self.stop_event.is_set():
            with self.lock:
                report = encode_triton_0x42(self.seq, self.left, self.right, self.paddles)
            self.seq = (self.seq + 1) & 0xFF
            os.write(self.fd, input_event(report))
            time.sleep(1.0 / self.rate_hz)

    def set_pads(self, left: PadInput, right: PadInput) -> None:
        with self.lock:
            self.left = left
            self.right = right

    def set_paddle(self, paddle: str, down: bool) -> None:
        with self.lock:
            if down:
                self.paddles.add(paddle)
            else:
                self.paddles.discard(paddle)

    def close(self) -> None:
        """Stops streaming, releases the paddles and removes the device."""
        if self.stop_event.is_set():
            return
        self.stop_event.set()
        for thread in self._threads:
            if thread.is_alive():
                thread.join(timeout=1.0)
        try:
            if self.paddles:
                released = encode_triton_0x42(self.seq, self.left, self.right)
                os.write(self.fd, input_event(released))
            os.write(self.fd, struct.pack("<I", UHID_DESTROY))
        except OSError:
            pass
        os.close(self.fd)


def parse_command(spec: str) -> list[Step]:
    """Turns one command into the states it plays; raises ValueError if it is malformed."""

    def seconds(ms: str) -> float:
        if int(ms) < 0:
            raise ValueError(f"negative duration in command: {spec!r}")
        return int(ms) / 1000.0

    def thumb(x, y, pressure, click: bool = False) -> PadInput:
        return PadInput(True, click, float(x), float(y), float(pressure))

    def on(side: str, pad: PadInput, hold: float) -> PadStep:
        return (pad, LIFTED, hold) if side == "left" else (LIFTED, pad, hold)

    match [part.strip() for part in spec.lower().split(":")]:
        case ["idle"]:
            return [(LIFTED, LIFTED, 0.2)]
        case ["idle", ms]:
            return [(LIFTED, LIFTED, seconds(ms))]
        case ["hover", ("left" | "right") as side, x, y, ms, *rest] if len(rest) <= 1:
            return [on(side, thumb(x, y, *rest or [HOVER_PRESSURE]), seconds(ms))]
        case ["click", ("left" | "right") as side, x, y, ms, *rest] if len(rest) <= 1:
            hover = thumb(x, y, HOVER_PRESSURE)
            press = thumb(x, y, *rest or [CLICK_PRESSURE], click=True)
            return [
                on(side, hover, BRIEF),
                on(side, press, seconds(ms)),
                on(side, hover, BRIEF),
                # Long enough to be reported: in TouchRelease mode the mod acts on the lift.
                (LIFTED, LIFTED, BRIEF),
            ]
        case ["dual", left_x, left_y, right_x, right_y, ms]:
            left = thumb(left_x, left_y, HOVER_PRESSURE)
            right = thumb(right_x, right_y, HOVER_PRESSURE)
            return [(left, right, seconds(ms))]
        case ["sweep", ("left" | "right") as side, *ends, ms] if len(ends) == 4:
            x0, y0, x1, y1 = map(float, ends)
            moves = max(2, int(ms) // 16)
            steps = []
            for i in range(moves + 1):
                x = x0 + (x1 - x0) * (i / moves)
                y = y0 + (y1 - y0) * (i / moves)
                steps.append(on(side, thumb(x, y, SWEEP_PRESSURE), seconds(ms) / (moves + 1)))
            return steps
        case ["paddle", paddle, ("down" | "up") as move] if paddle in TRITON_PADDLES:
            return [PaddleStep(paddle, move == "down")]
    raise ValueError(f"unknown or incomplete command: {spec!r}")


def play(dev: VirtualTriton, steps: list[Step]) -> None:
    for step in steps:
        if isinstance(step, PaddleStep):
            dev.set_paddle(step.paddle, step.down)
            time.sleep(BRIEF)
        else:
            left, right, hold = step
            dev.set_pads(left, right)
            time.sleep(hold)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("commands", nargs="*", metavar="COMMAND", help="played in order")
    parser.add_argument(
        "--stdin", action="store_true", help="then read more commands from stdin, one per line"
    )
    args = parser.parse_intermixed_args(argv)
    if not args.commands and not args.stdin:
        parser.error("give at least one command, or --stdin")
    # Reject typos before a fake controller shows up on the system.
    try:
        scripted = [(command, parse_command(command)) for command in args.commands]
    except ValueError as err:
        parser.error(str(err))

    dev = VirtualTriton(os.open("/dev/uhid", os.O_RDWR | os.O_CLOEXEC))

    def stop(_signum: int, _frame: object) -> None:
        raise SystemExit(0)

    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGTERM, stop)

    try:
        hidraw = dev.start()
        if hidraw is None:
            print("error: no readable /dev/hidrawN appeared for the controller", file=sys.stderr)
            return 1
        print(f"READY hidraw={hidraw} phys={SIM_PHYS}", flush=True)

        for command, steps in scripted:
            print(f"EXEC {command}", flush=True)
            play(dev, steps)

        if args.stdin:
            for line in map(str.strip, sys.stdin):
                if not line or line.startswith("#"):
                    continue
                if line == "quit":
                    break
                steps = parse_command(line)
                print(f"EXEC {line}", flush=True)
                play(dev, steps)
    finally:
        dev.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
