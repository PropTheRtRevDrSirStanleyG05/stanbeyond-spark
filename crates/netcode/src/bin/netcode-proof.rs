//! Two-process proof peer for the netcode crate.
//!
//! Runs ONE side of a 2-player session as its own OS process, with
//! scripted inputs, and writes a report file (per-tick checksums +
//! session stats). Run a host and a joiner as two processes and diff
//! their checksum sections: identical means the two processes agree.
//!
//! Usage:
//! ```text
//! netcode-proof --role host --bind 127.0.0.1:7777 --ticks 180 --delay 3 --sim scene --out /tmp/host.txt
//! netcode-proof --role join --bind 127.0.0.1:0 --peer 127.0.0.1:7777 --ticks 180 --delay 0 --sim scene --out /tmp/join.txt
//! ```
//! `--sim test` uses the deterministic integer sim; `--sim scene`
//! uses the real Rapier scene adapter. `--delay N` holds outgoing
//! packets N ticks (local latency simulation; forces rollbacks).
//! Exit 0 when the session ends with no desync and all remote inputs
//! confirmed; exit 1 otherwise.

use netcode::input::BUTTON_JUMP;
use netcode::{DeterministicSim, NetSession, PlayerInput, RollbackSim, SceneSim};
use std::env;
use std::fs;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

/// Scripted input: deterministic function of tick + player. MUST stay
/// identical to the one in `tests/two_instance.rs` — the proof is
/// meaningless if the two peers sample different inputs. Player 1 is
/// non-trivial from tick 0 (phase 2, full-left), so predictions of
/// NONE are wrong from the start and late packets must roll back.
fn scripted(tick: u64, player: usize) -> PlayerInput {
    let phase = (tick / 15 + player as u64 * 2) % 4;
    let move_x = match phase {
        0 => 127,
        1 => 0,
        2 => -127,
        _ => 64,
    };
    let mut buttons = 0;
    if tick % 37 == (player as u64 * 11) % 37 {
        buttons |= BUTTON_JUMP;
    }
    PlayerInput {
        buttons,
        move_x,
        move_y: 0,
    }
}

fn usage() -> ! {
    eprintln!(
        "usage: netcode-proof --role host|join --bind ADDR [--peer ADDR] \
         [--ticks N] [--delay N] [--sim test|scene] --out FILE"
    );
    std::process::exit(2);
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut role = String::new();
    let mut bind = String::new();
    let mut peer: Option<String> = None;
    let mut ticks: u32 = 180;
    let mut delay: u32 = 0;
    let mut sim_kind = "scene".to_string();
    let mut out = String::new();
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let value = |i: usize| -> String { args.get(i + 1).cloned().unwrap_or_else(|| usage()) };
        match flag {
            "--role" => role = value(i),
            "--bind" => bind = value(i),
            "--peer" => peer = Some(value(i)),
            "--ticks" => ticks = value(i).parse().unwrap_or_else(|_| usage()),
            "--delay" => delay = value(i).parse().unwrap_or_else(|_| usage()),
            "--sim" => sim_kind = value(i),
            "--out" => out = value(i),
            _ => usage(),
        }
        i += 2;
    }
    if (role != "host" && role != "join") || bind.is_empty() || out.is_empty() {
        usage();
    }
    if role == "join" && peer.is_none() {
        usage();
    }

    // Build one session of the requested sim kind and run it through
    // a shared runner (generic over the sim type).
    let report = match sim_kind.as_str() {
        "test" => run(
            DeterministicSim::new(),
            &role,
            &bind,
            peer.as_deref(),
            ticks,
            delay,
        ),
        "scene" => {
            let (scene, ids) = netcode::proof_scene();
            let sim = SceneSim::new(scene, ids).expect("proof scene must build");
            run(sim, &role, &bind, peer.as_deref(), ticks, delay)
        }
        other => {
            eprintln!("unknown --sim {other:?} (want test|scene)");
            return ExitCode::from(2);
        }
    };

    let text = report;
    if let Err(e) = fs::write(&out, &text) {
        eprintln!("cannot write {out}: {e}");
        return ExitCode::from(1);
    }
    println!("{out} written");
    println!("{}", text.lines().take(12).collect::<Vec<_>>().join("\n"));
    if text.contains("desynced=true") || text.contains("all_remote_confirmed=false") {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn run<S: RollbackSim>(
    sim: S,
    role: &str,
    bind: &str,
    peer: Option<&str>,
    ticks: u32,
    delay: u32,
) -> String {
    let slot = if role == "host" { 0 } else { 1 };
    let mut session = if role == "host" {
        NetSession::host(sim, bind).expect("host bind failed")
    } else {
        let host_addr: SocketAddr = peer.unwrap().parse().expect("bad --peer addr");
        NetSession::join(sim, host_addr).expect("join bind failed")
    };
    session.set_outgoing_delay_ticks(delay);
    for _ in 0..2000 {
        if session.pump_handshake() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        session.is_connected(),
        "{role} never completed the handshake"
    );
    // Pace the loop at ~60 Hz wall clock: the two processes have no
    // barrier, so wall-clock pacing is what keeps them roughly in step
    // — and what makes the outgoing delay (counted in sender ticks)
    // actually arrive late at the receiver instead of being absorbed
    // by one process racing ahead.
    for _ in 0..ticks {
        let start = std::time::Instant::now();
        session.tick(|t| scripted(t, slot));
        let elapsed = start.elapsed();
        if elapsed < Duration::from_millis(16) {
            std::thread::sleep(Duration::from_millis(16) - elapsed);
        }
    }
    let settled = session.settle(Duration::from_secs(10));
    let mut text = String::new();
    text.push_str(&format!("role={role}\n"));
    text.push_str(&format!("ticks={}\n", session.current_tick()));
    text.push_str(&format!("rollbacks={}\n", session.rollback_count()));
    text.push_str(&format!(
        "resimulated_ticks={}\n",
        session.resimulated_ticks()
    ));
    text.push_str(&format!("max_resimulated={}\n", session.max_resimulated()));
    text.push_str(&format!(
        "missed_rollbacks={}\n",
        session.missed_rollbacks()
    ));
    text.push_str(&format!("desynced={}\n", session.desynced()));
    text.push_str(&format!(
        "all_remote_confirmed={}\n",
        session.rollback().all_remote_confirmed()
    ));
    text.push_str(&format!("settled={settled}\n"));
    text.push_str(&format!(
        "packets_sent={} packets_received={} inputs_received={} checksums_received={}\n",
        session.stats().packets_sent,
        session.stats().packets_received,
        session.stats().inputs_received,
        session.stats().checksums_received
    ));
    text.push_str(&format!(
        "final_checksum={:016x}\n",
        session.rollback().sim().checksum()
    ));
    text.push_str("checksums:\n");
    for (tick, sum) in session.rollback().checksum_history() {
        text.push_str(&format!("{tick} {sum:016x}\n"));
    }
    text
}
