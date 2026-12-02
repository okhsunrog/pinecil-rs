//! Operator commands over RTT; no UART or extra GPIO wiring is required.
use embassy_time::Timer;
use pinecil_rs::settings::{Command, RotationMode};

#[cfg(feature = "pd-fault-injection")]
const PD_FAULT_HELP: &str = crate::pd_fault::Fault::HELP;
#[cfg(not(feature = "pd-fault-injection"))]
const PD_FAULT_HELP: &str = "";

fn execute(line: &[u8]) {
    let Ok(command) = core::str::from_utf8(line) else {
        log::warn!("RTT command must be UTF-8");
        return;
    };
    let command = command.trim();
    if command.is_empty() {
        return;
    }
    let handled = match command.split_once(' ') {
        Some(("settings", argument)) => {
            settings(argument);
            true
        }
        Some(("pd", argument)) => pd(argument),
        Some(("motion", "status")) => {
            motion_status();
            true
        }
        _ => false,
    };
    if !handled {
        log::warn!(
            "RTT commands: pd spr | pd status{} | motion status | settings status",
            PD_FAULT_HELP
        );
    }
}

fn settings(argument: &str) {
    let update = match argument {
        "status" => return settings_status(),
        #[cfg(feature = "storage-diagnostics")]
        "stress" => {
            crate::storage::STRESS.store(true, bl706_hal::portable_atomic::Ordering::Release);
            log::info!("Settings GC stress queued; requires heater OFF and SPR");
            return;
        }
        "defaults" => Some(Command::Defaults),
        "rotate auto" => Some(Command::Rotation(RotationMode::Auto)),
        "rotate left" => Some(Command::Rotation(RotationMode::Left)),
        "rotate right" => Some(Command::Rotation(RotationMode::Right)),
        _ => parse_value(argument, "temp ")
            .map(Command::Temperature)
            .or_else(|| parse_value(argument, "bright ").map(Command::Brightness)),
    };
    let Some(update) = update else {
        log::warn!(
            "Settings: status | temp 150..350 | bright 1..4 | rotate auto/right/left | defaults"
        );
        return;
    };
    if valid(update) {
        log::info!(
            "Settings command {:?}: {:?}",
            update,
            crate::storage::COMMANDS.try_send(update)
        );
    } else {
        log::warn!("Invalid settings value");
    }
}

fn parse_value<T: core::str::FromStr>(argument: &str, prefix: &str) -> Option<T> {
    argument.strip_prefix(prefix)?.parse().ok()
}

fn valid(update: Command) -> bool {
    match update {
        Command::Temperature(t) => {
            (pinecil_rs::settings::MIN_SETPOINT_C..=pinecil_rs::heater::MAX_TARGET_C).contains(&t)
        }
        Command::Brightness(b) => (1..=4).contains(&b),
        _ => true,
    }
}

fn settings_status() {
    if let Some(status) = crate::storage::STATUS.try_get() {
        log::info!("Settings {:?}; saved={:?}", status.phase, status.saved);
        log::info!("Flash {:?}", status.metrics);
    }
    log::info!(
        "Settings active={:?}",
        crate::APP_STATE.try_get().map(|s| s.ui.settings)
    );
}

/// Returns whether the argument was a `pd` command.
fn pd(argument: &str) -> bool {
    match argument {
        "spr" => {
            if !crate::control::heating_off() {
                log::warn!("PD SPR command rejected: switch heating OFF first");
                return true;
            }
            crate::pd::request_spr();
            log::info!("PD SPR requested; negotiation pending");
        }
        "status" => log::info!(
            "PD status: spr_requested={} spr_ready={} power={:?}",
            crate::pd::spr_requested(),
            crate::pd::spr_ready(),
            crate::pd::STATUS.try_get()
        ),
        #[cfg(feature = "pd-fault-injection")]
        _ if let Some(fault) = crate::pd_fault::Fault::parse(argument) => {
            crate::pd_fault::queue(fault)
        }
        _ => return false,
    }
    true
}

fn motion_status() {
    if let Some(state) = crate::accelerometer::MOTION.try_get() {
        log::info!(
            "Motion {:?}, idle_ms={:?}",
            state,
            state.idle_ms(embassy_time::Instant::now().as_millis())
        );
    }
}

#[embassy_executor::task]
pub async fn run(mut input: rtt_target::DownChannel) {
    let mut line = heapless::Vec::<u8, 32>::new();
    let mut discarded = false;
    loop {
        let mut bytes = [0; 64];
        let n = input.read(&mut bytes);
        for &byte in &bytes[..n] {
            if byte == b'\n' {
                if discarded {
                    log::warn!("RTT command too long; discarded");
                } else {
                    execute(&line);
                }
                line.clear();
                discarded = false;
            } else if line.push(byte).is_err() {
                discarded = true;
            }
        }
        Timer::after_millis(20).await;
    }
}
