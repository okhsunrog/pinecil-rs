//! Probe connection, ELF symbols and the host clock.
use anyhow::{Context, Result, bail};
use object::{Object, ObjectSymbol};
use probe_rs::{
    MemoryInterface, Permissions, Session,
    probe::{WireProtocol, list::Lister},
};
use std::{collections::HashMap, path::Path};

#[derive(clap::Args, Clone, Debug)]
pub struct ProbeOptions {
    /// probe-rs target name.
    #[arg(long, default_value = "BL706", global = true)]
    pub chip: String,
    /// JTAG clock in kHz.
    #[arg(long, default_value_t = 1000, global = true)]
    pub speed: u32,
    /// Probe selector, VID:PID or VID:PID:SERIAL; the first probe by default.
    #[arg(long, env = "PROBE_RS_PROBE", global = true)]
    pub probe: Option<String>,
}

/// Attach without halting or resetting the target.
pub fn open_session(options: &ProbeOptions) -> Result<Session> {
    let lister = Lister::new();
    let mut probe = match &options.probe {
        Some(selector) => lister
            .open(selector.parse::<probe_rs::probe::DebugProbeSelector>()?)
            .with_context(|| format!("opening probe {selector}"))?,
        None => {
            let probes = lister.list_all();
            let Some(info) = probes.first() else {
                bail!("no debug probe found");
            };
            info.open().context("opening the first debug probe")?
        }
    };
    probe.select_protocol(WireProtocol::Jtag)?;
    probe.set_speed(options.speed)?;
    Ok(probe.attach(options.chip.as_str(), Permissions::default())?)
}

pub struct Symbols(HashMap<String, u64>);

impl Symbols {
    pub fn load(elf: &Path) -> Result<Self> {
        let data = std::fs::read(elf).with_context(|| format!("reading {}", elf.display()))?;
        let file =
            object::File::parse(&*data).with_context(|| format!("parsing {}", elf.display()))?;
        let symbols = file
            .symbols()
            .filter_map(|s| Some((s.name().ok()?.to_owned(), s.address())))
            .filter(|(name, _)| !name.is_empty())
            .collect();
        Ok(Self(symbols))
    }

    pub fn get(&self, name: &str) -> Option<u64> {
        self.0.get(name).copied()
    }

    pub fn require(&self, name: &str) -> Result<u64> {
        self.get(name)
            .with_context(|| format!("the ELF has no {name} symbol"))
    }
}

pub fn read_words(
    memory: &mut impl MemoryInterface,
    address: u64,
    count: usize,
) -> Result<Vec<u32>> {
    let mut words = vec![0; count];
    memory.read_32(address, &mut words)?;
    Ok(words)
}

/// CLOCK_MONOTONIC in seconds, the clock of Python's `time.monotonic()` on
/// Linux, so captures line up with other host recorders.
pub fn host_monotonic() -> f64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}
