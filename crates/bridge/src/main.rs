mod hid;
mod triton;

use std::collections::HashSet;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use er_sc_protocol::{
    DEFAULT_UDP_PORT, PadLayout, PadSample, TouchpadPacket, resolve_zone,
};
use tracing::{debug, info, warn};

use crate::hid::{OpenHidraw, discover_steam_controllers, open_readonly, poll_readable};
use crate::triton::{ParsedReport, parse_report};

struct CliArgs {
    host: String,
    port: u16,
    monitor: bool,
    dump_raw: bool,
    list_only: bool,
}

impl Default for CliArgs {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: DEFAULT_UDP_PORT,
            monitor: false,
            dump_raw: false,
            list_only: false,
        }
    }
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = CliArgs::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--host" => {
                args.host = it.next().ok_or("--host requires an IP address")?;
            }
            "--port" => {
                let raw = it.next().ok_or("--port requires a port number")?;
                args.port = raw.parse().map_err(|_| format!("invalid port: {raw}"))?;
            }
            "--monitor" => args.monitor = true,
            "--dump-raw" => args.dump_raw = true,
            "--list" => args.list_only = true,
            "-h" | "--help" => {
                println!(
                    "er-sc-bridge — Passive Linux Steam Controller touchpad bridge for Elden Ring\n\
                     \n\
                     USAGE:\n\
                       er-sc-bridge [OPTIONS]\n\
                     \n\
                     OPTIONS:\n\
                       --host <IP>     Target UDP host (default: 127.0.0.1)\n\
                       --port <PORT>   Target UDP port (default: {DEFAULT_UDP_PORT})\n\
                       --monitor       Print live touchpad state and resolved zones to stdout\n\
                       --dump-raw      Log raw HID report IDs and hex bytes for debugging\n\
                       --list          List detected Steam Controller hidraw devices and exit\n\
                       -h, --help      Show this help message"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other} (try --help)")),
        }
    }
    Ok(args)
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    };

    if args.list_only {
        let found = discover_steam_controllers();
        if found.is_empty() {
            println!("No supported Valve Steam Controller hidraw devices found.");
        } else {
            for dev in found {
                println!(
                    "{}  {:04x}:{:04x}  if={:?}  name={:?}  phys={}",
                    dev.dev_path.display(),
                    dev.vendor_id,
                    dev.product_id,
                    dev.interface_num,
                    dev.name,
                    dev.phys
                );
            }
        }
        return;
    }

    let target: SocketAddr = format!("{}:{}", args.host, args.port)
        .parse()
        .expect("invalid host:port");
    let socket = UdpSocket::bind("127.0.0.1:0").expect("failed to bind local UDP socket");
    socket
        .set_nonblocking(true)
        .expect("failed to set non-blocking UDP socket");

    info!(
        target = %target,
        monitor = args.monitor,
        "Starting Steam Controller touchpad bridge (read-only hidraw, Steam Input safe)"
    );

    let start_time = Instant::now();
    let mut devices: Vec<OpenHidraw> = Vec::new();
    let mut last_scan = Instant::now() - Duration::from_secs(10);
    let mut last_heartbeat = Instant::now() - Duration::from_secs(10);
    let mut last_packet_rx: Option<Instant> = None;

    let mut packet = TouchpadPacket::default();
    let mut seq: u32 = 0;
    let mut last_sent_pads = (PadSample::default(), PadSample::default(), false);
    let mut prev_mon_left = None;
    let mut prev_mon_right = None;

    let mut raw_buf = [0u8; 64];

    loop {
        // Periodically scan for newly plugged or woken Steam Controller hidraw devices.
        if last_scan.elapsed() >= Duration::from_secs(2) {
            rescan_devices(&mut devices);
            last_scan = Instant::now();
        }

        let ready = match poll_readable(&devices, 50) {
            Ok(r) => r,
            Err(e) => {
                warn!("hidraw poll error: {e}");
                Vec::new()
            }
        };

        let mut remove_indices = Vec::new();
        let mut state_changed = false;

        for idx in ready {
            loop {
                match devices[idx].read_report(&mut raw_buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let pid = devices[idx].info.product_id;
                        if args.dump_raw {
                            info!(
                                dev = %devices[idx].info.dev_path.display(),
                                len = n,
                                report_id = format_args!("0x{:02x}", raw_buf[0]),
                                bytes = format_args!("{:02x?}", &raw_buf[..n.min(34)]),
                                "raw HID report"
                            );
                        }
                        match parse_report(pid, &raw_buf[..n]) {
                            ParsedReport::State {
                                left,
                                right,
                                left_grip_touched,
                                right_grip_touched,
                            } => {
                                devices[idx].active_wireless = true;
                                last_packet_rx = Some(Instant::now());
                                packet.connected = true;
                                packet.left = left;
                                packet.right = right;
                                packet.left_grip_touched = left_grip_touched;
                                packet.right_grip_touched = right_grip_touched;

                                let cur = (left, right, true);
                                if cur != last_sent_pads {
                                    state_changed = true;
                                    last_sent_pads = cur;
                                }
                            }
                            ParsedReport::Wireless { connected } => {
                                devices[idx].active_wireless = connected;
                                info!(
                                    dev = %devices[idx].info.dev_path.display(),
                                    connected,
                                    "Steam Controller wireless link event"
                                );
                                if !connected && !devices.iter().any(|d| d.active_wireless) {
                                    packet.connected = false;
                                    packet.left = PadSample::default();
                                    packet.right = PadSample::default();
                                    state_changed = true;
                                    last_sent_pads = (packet.left, packet.right, false);
                                }
                            }
                            ParsedReport::Ignored => {}
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => {
                        warn!(
                            dev = %devices[idx].info.dev_path.display(),
                            error = %e,
                            "hidraw read failed; closing device for rescan"
                        );
                        remove_indices.push(idx);
                        break;
                    }
                }
            }
        }

        for idx in remove_indices.into_iter().rev() {
            devices.remove(idx);
        }

        // If no state reports arrived for 5 seconds on a wireless Puck, mark disconnected
        // so the in-game overlay doesn't stay stuck on stale touches.
        if packet.connected
            && let Some(rx) = last_packet_rx
            && rx.elapsed() >= Duration::from_secs(5)
        {
            debug!("No controller HID reports for 5s; clearing stale touch state");
            packet.connected = false;
            packet.left = PadSample::default();
            packet.right = PadSample::default();
            state_changed = true;
            last_sent_pads = (packet.left, packet.right, false);
        }

        let heartbeat_due = last_heartbeat.elapsed() >= Duration::from_millis(100);
        if state_changed || heartbeat_due {
            seq = seq.wrapping_add(1);
            packet.seq = seq;
            packet.timestamp_ms = start_time.elapsed().as_millis() as u32;

            let wire = packet.encode();
            if let Err(e) = socket.send_to(&wire, target)
                && e.kind() != io::ErrorKind::WouldBlock
            {
                debug!("UDP send_to error (game may not be running): {e}");
            }
            last_heartbeat = Instant::now();

            if args.monitor && state_changed {
                let r_zone = resolve_zone(PadLayout::Radial8, packet.right, 0.24, 6.0, prev_mon_right);
                let l_zone = resolve_zone(PadLayout::Radial4, packet.left, 0.24, 6.0, prev_mon_left);
                prev_mon_right = r_zone;
                prev_mon_left = l_zone;
                println!(
                    "conn={} | R[t={} c={} ({:+.2},{:+.2}) p={:.2} z={:?}] | L[t={} c={} ({:+.2},{:+.2}) p={:.2} z={:?}]",
                    packet.connected as u8,
                    packet.right.touched as u8,
                    packet.right.clicked as u8,
                    packet.right.x,
                    packet.right.y,
                    packet.right.pressure,
                    r_zone,
                    packet.left.touched as u8,
                    packet.left.clicked as u8,
                    packet.left.x,
                    packet.left.y,
                    packet.left.pressure,
                    l_zone,
                );
            }
        }
    }
}

fn rescan_devices(open_devices: &mut Vec<OpenHidraw>) {
    let discovered = discover_steam_controllers();
    let existing: HashSet<PathBuf> = open_devices
        .iter()
        .map(|d| d.info.dev_path.clone())
        .collect();

    for info in discovered {
        if existing.contains(&info.dev_path) {
            continue;
        }
        let path_display = info.dev_path.display().to_string();
        let pid = info.product_id;
        let ifnum = info.interface_num;
        match open_readonly(info) {
            Ok(opened) => {
                info!(
                    dev = %path_display,
                    pid = format_args!("0x{:04x}", pid),
                    interface = ?ifnum,
                    "Attached to Steam Controller hidraw (read-only)"
                );
                open_devices.push(opened);
            }
            Err(e) => {
                warn!(dev = %path_display, error = %e, "Could not open hidraw device");
            }
        }
    }
}
