//! Flash, RTT monitor and diagnostics for pinecil-rs through the probe-rs
//! library. Replaces the OpenOCD TCL helpers and reattaches RTT after the
//! iron loses power, e.g. when a PD source resets VBUS.
mod link;
mod monitor;
mod snapshot;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use link::{ProbeOptions, Symbols, open_session};
use monitor::{Monitor, MonitorOptions};
use probe_rs::MemoryInterface;
use probe_rs::Session;
use probe_rs::flashing::{
    DownloadOptions, ElfLoader, ElfOptions, FlashProgress, ProgressEvent, ProgressOperation,
    download_file_with_options,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(flatten)]
    probe: ProbeOptions,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Program and verify a prepared .flash.elf, reset the core, then monitor.
    Run {
        /// Bootable image from tools/flash_image.py.
        flash_elf: PathBuf,
        /// ELF with the symbols (_SEGGER_RTT, mailboxes); defaults to FLASH_ELF.
        #[arg(long)]
        elf: Option<PathBuf>,
        #[command(flatten)]
        monitor: MonitorOptions,
    },
    /// Monitor the running image without flashing, halting or resetting it.
    Attach {
        /// The exact ELF running on the target.
        #[arg(default_value = "target/riscv32imfc-unknown-none-elf/release/pinecil-rs")]
        elf: PathBuf,
        /// Restart the image from flash first.
        #[arg(long)]
        reset: bool,
        #[command(flatten)]
        monitor: MonitorOptions,
    },
    /// Freeze the BLE flight recorder and save it with halted MMIO reads.
    BleSnapshot { elf: PathBuf, output: PathBuf },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        ctrlc::set_handler(move || stop.store(true, std::sync::atomic::Ordering::Relaxed))
            .context("installing the Ctrl+C handler")?;
    }
    match &cli.command {
        Command::Run {
            flash_elf,
            elf,
            monitor,
        } => {
            let symbols = Symbols::load(elf.as_ref().unwrap_or(flash_elf))?;
            let monitor = Monitor::new(&cli.probe, monitor, &symbols, stop)?;
            let mut session = open_session(&cli.probe)?;
            flash(&mut session, flash_elf)?;
            restart(&mut session, symbols.require("_SEGGER_RTT")?)?;
            monitor.run(Some(session))
        }
        Command::Attach {
            elf,
            reset,
            monitor,
        } => {
            let symbols = Symbols::load(elf)?;
            let monitor = Monitor::new(&cli.probe, monitor, &symbols, stop)?;
            let session = if *reset {
                let mut session = open_session(&cli.probe)?;
                restart(&mut session, symbols.require("_SEGGER_RTT")?)?;
                Some(session)
            } else {
                None
            };
            monitor.run(session)
        }
        Command::BleSnapshot { elf, output } => snapshot::run(&cli.probe, elf, output),
    }
}

fn flash(session: &mut Session, image: &Path) -> Result<()> {
    let started = Instant::now();
    let mut totals = [0u64; 3];
    let mut done = [0u64; 3];
    let mut shown = [u64::MAX; 3];
    let index = |operation: ProgressOperation| match operation {
        ProgressOperation::Erase => Some(0),
        ProgressOperation::Program => Some(1),
        ProgressOperation::Verify => Some(2),
        _ => None,
    };
    let mut options = DownloadOptions::default();
    options.verify = true;
    options.progress = FlashProgress::new(move |event| match event {
        ProgressEvent::AddProgressBar {
            operation,
            total: Some(total),
        } => {
            if let Some(i) = index(operation) {
                totals[i] = total;
            }
        }
        ProgressEvent::Progress {
            operation, size, ..
        } => {
            if let Some(i) = index(operation) {
                done[i] += size;
                let percent = (done[i] * 100).checked_div(totals[i]).unwrap_or(0) / 10 * 10;
                if percent != shown[i] {
                    shown[i] = percent;
                    eprintln!("[probe] {operation:?} {percent}%");
                }
            }
        }
        ProgressEvent::Failed(operation) => eprintln!("[probe] {operation:?} failed"),
        ProgressEvent::DiagnosticMessage { message } => eprintln!("[probe] {message}"),
        _ => {}
    });
    eprintln!("[probe] programming {}", image.display());
    let registry = probe_rs::config::Registry::from_builtin_families();
    download_file_with_options(
        session,
        &registry,
        image,
        ElfLoader(ElfOptions::default()),
        options,
    )
    .with_context(|| format!("programming {}", image.display()))?;
    eprintln!(
        "[probe] programmed and verified in {:.1} s",
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Restart the image from flash. RAM survives the reset, so the previous run's
/// RTT control block is erased first: the monitor must not attach to it before
/// the image sets up its own.
fn restart(session: &mut Session, rtt_control: u64) -> Result<()> {
    eprintln!("[probe] restarting from flash");
    // On BL706 this parks the core and arms a RAM stub that performs the real
    // system reset into flash boot when the core resumes.
    session.prepare_running_on_flash(0)?;
    let mut core = session.core(0)?;
    core.write_8(rtt_control, &[0; 16])?;
    core.run()?;
    Ok(())
}
