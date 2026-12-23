"""Tests for triton_uhid_sim.py. A socket stands in for /dev/uhid, so no device is created."""

import contextlib
import io
import os
import socket
import struct
import unittest
from pathlib import Path
from unittest import mock

import triton_uhid_sim as sim

REPO = Path(__file__).resolve().parent.parent


class ReportTest(unittest.TestCase):
    # Bugs caught: 0, False positives: 0
    def test_report_is_the_one_the_mod_parser_is_tested_with(self) -> None:
        fixture = REPO / "crates/core/testdata/triton_sim_report.hex"
        report = sim.encode_triton_0x42(
            0xA5,
            left=sim.PadInput(touched=True, x=-0.25, y=0.5, pressure=0.12),
            right=sim.PadInput(touched=True, clicked=True, x=0.75, y=-0.8, pressure=0.45),
        )
        self.assertEqual(report, bytes.fromhex(fixture.read_text()))

    # Bugs caught: 0, False positives: 0
    def test_each_touch_and_click_has_its_own_button_bit(self) -> None:
        touch, click = sim.PadInput(touched=True), sim.PadInput(clicked=True)
        for left, right, buttons in [
            (touch, sim.LIFTED, 0x0200_0000),
            (click, sim.LIFTED, 0x0400_0000),
            (sim.LIFTED, touch, 0x0020_0000),
            (sim.LIFTED, click, 0x0040_0000),
        ]:
            report = sim.encode_triton_0x42(0, left, right)
            self.assertEqual(struct.unpack_from("<I", report, 2)[0], buttons)

    # Bugs caught: 0, False positives: 0
    def test_paddle_reports_are_the_ones_the_mod_parser_is_tested_with(self) -> None:
        fixture = REPO / "crates/core/testdata/triton_sim_paddles.txt"
        reports = dict(line.split(maxsplit=1) for line in fixture.read_text().splitlines())
        self.assertEqual(set(reports), set(sim.TRITON_PADDLES))
        for paddle, report in reports.items():
            with self.subTest(paddle):
                encoded = sim.encode_triton_0x42(0, sim.LIFTED, sim.LIFTED, [paddle])
                self.assertEqual(encoded, bytes.fromhex(report))

    # Bugs caught: 0, False positives: 0
    def test_out_of_range_input_is_clamped(self) -> None:
        pad = sim.PadInput(touched=True, x=9.0, y=9.0, pressure=9.0)
        report = sim.encode_triton_0x42(0, pad, pad)
        self.assertEqual(struct.unpack_from("<hhH", report, 18), (32767, -32767, 65535))


class CommandTest(unittest.TestCase):
    # Bugs caught: 0, False positives: 0
    def test_click_touches_presses_releases_and_lifts_one_pad(self) -> None:
        steps = sim.parse_command("click:right:0.5:-0.8:250")
        self.assertTrue(all(left == sim.LIFTED for left, _, _ in steps))
        self.assertEqual(
            [(right.touched, right.clicked) for _, right, _ in steps],
            [(True, False), (True, True), (True, False), (False, False)],
        )
        _, press, hold = steps[1]
        self.assertEqual((press.x, press.y, hold), (0.5, -0.8, 0.25))
        # A state shorter than the 8 ms between reports may never reach the mod.
        self.assertGreater(min(hold for _, _, hold in steps), 0.02)

    # Bugs caught: 0, False positives: 0
    def test_hover_and_dual_stay_on_the_pads(self) -> None:
        ((left, right, hold),) = sim.parse_command("hover:LEFT:-0.5:0.25:600:0.3")
        self.assertEqual(left, sim.PadInput(True, False, -0.5, 0.25, 0.3))
        self.assertEqual((right, hold), (sim.LIFTED, 0.6))

        ((left, right, hold),) = sim.parse_command("dual:-0.5:0:0.5:1:40")
        self.assertEqual((left.x, left.y, right.x, right.y), (-0.5, 0.0, 0.5, 1.0))
        self.assertTrue(left.touched and right.touched)
        self.assertEqual(hold, 0.04)

    # Bugs caught: 0, False positives: 0
    def test_sweep_runs_from_start_to_end_in_the_given_time(self) -> None:
        steps = sim.parse_command("sweep:left:-1:0:1:0.5:160")
        path = [(left.x, left.y) for left, _, _ in steps]
        self.assertEqual((path[0], path[-1]), ((-1.0, 0.0), (1.0, 0.5)))
        self.assertEqual(path, sorted(path))
        self.assertTrue(all(left.touched and not left.clicked for left, _, _ in steps))
        self.assertAlmostEqual(sum(hold for _, _, hold in steps), 0.16)

    # Bugs caught: 0, False positives: 0
    def test_a_malformed_command_is_rejected_before_the_device_is_opened(self) -> None:
        for command in [
            "",
            "jump:100",
            "hover:right:0:0",
            "hover:right:0::250:1",
            "hover:middle:0:0:100",
            "click:left:north:0:100",
            "idle:-5",
            "paddle:r5",
            "paddle:r6:down",
            "paddle:l4:press",
        ]:
            with (
                self.subTest(command),
                mock.patch.object(sim.os, "open", side_effect=AssertionError("device opened")),
                contextlib.redirect_stderr(io.StringIO()),
            ):
                with self.assertRaises(SystemExit) as stopped:
                    sim.main(["idle:0", command])
                self.assertEqual(stopped.exception.code, 2)


@unittest.skipUnless(hasattr(socket, "SOCK_SEQPACKET"), "needs Linux packet sockets")
class DeviceTest(unittest.TestCase):
    """Plays the kernel's side of the /dev/uhid protocol (struct uhid_event, <linux/uhid.h>)."""

    def setUp(self) -> None:
        self.kernel, device = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
        self.addCleanup(self.kernel.close)
        self.kernel.settimeout(5)
        self.dev = sim.VirtualTriton(device.detach(), rate_hz=500)
        self.addCleanup(self.dev.close)
        found = mock.patch.object(self.dev, "_find_hidraw", return_value=os.devnull)
        found.start()
        self.addCleanup(found.stop)

    def receive(self, wanted: int) -> bytes:
        """The next event of the wanted type, skipping a limited number of others."""
        for _ in range(500):
            event = self.kernel.recv(sim.UHID_EVENT_SIZE)
            if struct.unpack_from("<I", event)[0] == wanted:
                return event
        self.fail(f"no event of type {wanted}")

    # Bugs caught: 0, False positives: 0
    def test_creates_the_device_streams_reports_and_removes_it(self) -> None:
        self.dev.start()
        create = self.kernel.recv(sim.UHID_EVENT_SIZE)
        self.assertEqual(len(create), sim.UHID_EVENT_SIZE)
        self.assertEqual(struct.unpack_from("<I", create)[0], sim.UHID_CREATE2)
        size, _bus, vendor, product = struct.unpack_from("<HHII", create, 260)
        self.assertEqual((vendor, product), (0x28DE, 0x1302))
        self.assertEqual(create[280 : 280 + size], sim.TRITON_SIM_RDESC)

        reports = []
        for _ in range(3):
            event = self.receive(sim.UHID_INPUT2)
            size = struct.unpack_from("<H", event, 4)[0]
            reports.append(event[6 : 6 + size])
        self.assertEqual([report[1] for report in reports], [0, 1, 2])
        # Every report has the size the descriptor declares: the report ID and its data bytes.
        count = sim.TRITON_SIM_RDESC.index(bytes([0x81, 0x02])) - 1
        self.assertEqual({len(report) for report in reports}, {1 + sim.TRITON_SIM_RDESC[count]})

        pad = sim.PadInput(touched=True, x=1.0)
        self.dev.set_pads(sim.LIFTED, pad)
        touched = sim.encode_triton_0x42(0, sim.LIFTED, pad)[2:]
        later = [self.receive(sim.UHID_INPUT2)[8:60] for _ in range(100)]
        self.assertEqual(later[-1], touched)

        self.dev.close()
        self.receive(sim.UHID_DESTROY)
        self.assertEqual(self.kernel.recv(sim.UHID_EVENT_SIZE), b"")

    def report_after(self, *commands: str) -> bytes:
        """What the controller reports once the commands were played."""
        for command in commands:
            sim.play(self.dev, sim.parse_command(command))
        # Skip the reports sent while the commands were playing, and one that may have been on its
        # way when the last one changed something.
        self.kernel.setblocking(False)
        with contextlib.suppress(BlockingIOError):
            while self.kernel.recv(sim.UHID_EVENT_SIZE):
                pass
        self.kernel.settimeout(5)
        self.receive(sim.UHID_INPUT2)
        return self.receive(sim.UHID_INPUT2)[8:60]

    # Bugs caught: 0, False positives: 0
    def test_a_paddle_stays_down_while_the_pads_are_used(self) -> None:
        pad = sim.PadInput(touched=True, x=0.5, pressure=sim.HOVER_PRESSURE)

        def report(pad: sim.PadInput, *paddles: str) -> bytes:
            return sim.encode_triton_0x42(0, sim.LIFTED, pad, paddles)[2:]

        self.dev.start()
        self.assertEqual(
            self.report_after("paddle:R5:down", "hover:right:0.5:0:0"), report(pad, "r5")
        )
        self.assertEqual(self.report_after("paddle:l4:down"), report(pad, "l4", "r5"))
        self.assertEqual(self.report_after("paddle:r5:up"), report(pad, "l4"))
        self.assertEqual(self.report_after("idle:0"), report(sim.LIFTED, "l4"))

    # Bugs caught: 0, False positives: 0
    def test_a_quick_tap_of_a_paddle_is_reported(self) -> None:
        self.dev.rate_hz = 125  # as often as the simulator really reports
        self.dev.start()
        for command in ["paddle:r5:down", "paddle:r5:up"]:
            sim.play(self.dev, sim.parse_command(command))
        # In the order they were sent, read while the controller is there: unread reports would
        # block it, and close() with it, once the socket is full.
        buttons = (
            struct.unpack_from("<I", self.receive(sim.UHID_INPUT2), 8)[0] for _ in range(125)
        )
        self.assertIn(sim.TRITON_PADDLES["r5"], buttons, "never reported as pressed")
        self.assertIn(0, buttons, "never reported as released")

    # Bugs caught: 0, False positives: 0
    def test_a_held_paddle_is_released_before_the_controller_goes(self) -> None:
        self.dev.start()
        self.report_after("paddle:r5:down")
        self.dev.close()
        events = []
        while event := self.kernel.recv(sim.UHID_EVENT_SIZE):
            events.append(event)
        self.assertEqual(struct.unpack_from("<I", events[-1])[0], sim.UHID_DESTROY)
        self.assertEqual(struct.unpack_from("<I", events[-2])[0], sim.UHID_INPUT2)
        self.assertEqual(struct.unpack_from("<I", events[-2], 8)[0], 0)

    # Bugs caught: 0, False positives: 0
    def test_answers_feature_report_requests(self) -> None:
        self.dev.start()
        self.kernel.send(struct.pack("<IIBB", sim.UHID_GET_REPORT, 7, 0x01, 0))
        reply = self.receive(sim.UHID_GET_REPORT_REPLY)
        request, error, size = struct.unpack_from("<IHH", reply, 4)
        self.assertEqual((request, error), (7, 0))
        self.assertEqual(reply[12 : 12 + size], b"\x01" + bytes(63))

        self.kernel.send(struct.pack("<IIBBH", sim.UHID_SET_REPORT, 8, 0x01, 0, 64) + bytes(64))
        reply = self.receive(sim.UHID_SET_REPORT_REPLY)
        self.assertEqual(struct.unpack_from("<IH", reply, 4), (8, 0))

    # Bugs caught: 0, False positives: 0
    def test_plays_nothing_when_the_game_could_not_read_the_controller(self) -> None:
        kernel, device = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
        self.addCleanup(kernel.close)
        errors = io.StringIO()
        with (
            mock.patch.object(sim.os, "open", return_value=device.detach()),
            mock.patch.object(sim.signal, "signal"),
            mock.patch.object(sim, "HIDRAW_TIMEOUT", 0.0),
            mock.patch.object(sim, "play") as play,
            contextlib.redirect_stderr(errors),
        ):
            self.assertEqual(sim.main(["idle:0"]), 1)
        play.assert_not_called()
        self.assertIn("/dev/hidrawN", errors.getvalue())


if __name__ == "__main__":
    unittest.main()
