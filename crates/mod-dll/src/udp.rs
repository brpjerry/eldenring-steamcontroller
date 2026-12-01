use std::net::UdpSocket;
use std::sync::Arc;
use std::time::{Duration, Instant};

use er_sc_protocol::{PACKET_SIZE, TouchpadPacket};
use tracing::{info, warn};

use crate::state::SharedState;

/// Spawns the background localhost UDP receiver listening for packets from `er-sc-bridge`.
pub fn spawn_udp_listener(shared: Arc<SharedState>, port: u16) {
    std::thread::Builder::new()
        .name("er-sc-udp".to_string())
        .spawn(move || {
            let bind_addr = format!("127.0.0.1:{port}");
            let socket = match UdpSocket::bind(&bind_addr) {
                Ok(s) => s,
                Err(e) => {
                    warn!("Failed to bind UDP socket on {bind_addr}: {e}");
                    return;
                }
            };
            let _ = socket.set_read_timeout(Some(Duration::from_millis(250)));
            info!("Listening for Steam Controller touchpad packets on udp://{bind_addr}");

            let mut buf = [0u8; 256];
            loop {
                match socket.recv_from(&mut buf) {
                    Ok((len, _addr)) if len >= PACKET_SIZE => {
                        if let Some(pkt) = TouchpadPacket::decode(&buf[..len])
                            && let Ok(mut guard) = shared.udp.lock()
                        {
                            guard.packet = pkt;
                            guard.received_at = Some(Instant::now());
                            guard.total_packets = guard.total_packets.saturating_add(1);
                        }
                    }
                    Ok(_) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(e) => {
                        warn!("UDP recv_from error: {e}");
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        })
        .expect("failed to spawn UDP listener thread");
}
