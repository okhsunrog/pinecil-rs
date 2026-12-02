//! RTT monitor: text channel 0, stdin to down-channel 0, the pd-diagnostics
//! binary stream and RAM trace, diagnostic mailboxes, and reattaching after
//! the target loses power (a PD source reset, a Hard Reset).
use crate::link::{ProbeOptions, Symbols, host_monotonic, open_session, read_words};
use anyhow::{Context, Result, bail, ensure};
use probe_rs::{
    Core, MemoryInterface, Session,
    rtt::{Rtt, RttTarget},
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs::File,
    io::{BufRead, BufWriter, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(20);
const RETRY: Duration = Duration::from_millis(500);
/// How long a freshly reset or powered target may take to set up RTT.
const RTT_SETUP: Duration = Duration::from_secs(2);
/// One pd-diagnostics record: start, end, meta and 32 data bytes.
const RECORD_LEN: usize = 44;
const TRACE_CAPACITY: u32 = 256;
const HEATER_MAILBOX_MAGIC: u32 = 0x4854_5231;

#[derive(clap::Args, Debug, Default)]
pub struct MonitorOptions {
    /// Stop after this many seconds; by default run until Ctrl+C.
    #[arg(long)]
    pub seconds: Option<f64>,
    /// Send a line to RTT down-channel 0 once attached, e.g. "pd spr"; repeatable.
    #[arg(long = "send", value_name = "LINE")]
    pub send: Vec<String>,
    /// Decode the binary RTT channel 1 (pd-diagnostics) into this JSONL file.
    #[arg(long, value_name = "FILE")]
    pub stream_output: Option<PathBuf>,
    /// Save the bounded PD_TRACE RAM records (pd-manual-start) as JSON.
    #[arg(long, value_name = "FILE")]
    pub trace_output: Option<PathBuf>,
    /// Write PD_START (pd-manual-start): 1 starts PD, 2 runs the I2C
    /// cancellation test and waits again.
    #[arg(long, value_name = "1|2", value_parser = clap::value_parser!(u32).range(1..=2))]
    pub start_pd: Option<u32>,
    /// Bounded heater qualification command (heater-diagnostics).
    #[arg(long, value_name = "1..6", value_parser = clap::value_parser!(u32).range(1..=6))]
    pub heater_command: Option<u32>,
    /// Set PD_VERBOSE_HEARTBEAT (pd-diagnostics; stable 5 V only).
    #[arg(long, value_name = "0|1", value_parser = clap::value_parser!(u32).range(0..=1))]
    pub verbose_heartbeat: Option<u32>,
    /// Exit when the connection is lost instead of reattaching.
    #[arg(long)]
    pub no_reconnect: bool,
    /// Do not forward stdin lines to RTT down-channel 0.
    #[arg(long)]
    pub no_input: bool,
    /// Reattach after this many seconds without text on channel 0; the
    /// firmware logs a heartbeat every second. 0 disables.
    #[arg(long, value_name = "SECONDS", default_value_t = 5.0)]
    pub silence_timeout: f64,
}

struct Link {
    session: Session,
    rtt: Rtt,
    last_text: Instant,
}

#[derive(Default)]
struct Trace {
    count: u32,
    events: Vec<Value>,
}

pub struct Monitor<'a> {
    probe: &'a ProbeOptions,
    options: &'a MonitorOptions,
    symbols: &'a Symbols,
    control: u64,
    stop: Arc<AtomicBool>,
    input: Option<Receiver<Vec<u8>>>,
    outgoing: VecDeque<u8>,
    stream: Option<BufWriter<File>>,
    pending_stream: Vec<u8>,
    trace: Option<Trace>,
    line_start: bool,
}

impl<'a> Monitor<'a> {
    pub fn new(
        probe: &'a ProbeOptions,
        options: &'a MonitorOptions,
        symbols: &'a Symbols,
        stop: Arc<AtomicBool>,
    ) -> Result<Self> {
        let control = symbols.require("_SEGGER_RTT")?;
        if options.trace_output.is_some() {
            symbols
                .require("PD_TRACE")
                .context("--trace-output needs a pd-manual-start build")?;
            symbols.require("PD_TRACE_COUNT")?;
        }
        if options.start_pd.is_some() {
            symbols
                .require("PD_START")
                .context("--start-pd needs a pd-manual-start build")?;
        }
        if options.verbose_heartbeat.is_some() {
            symbols
                .require("PD_VERBOSE_HEARTBEAT")
                .context("--verbose-heartbeat needs a pd-diagnostics build")?;
        }
        if options.heater_command.is_some() {
            let mailbox = symbols
                .require("HEATER_TEST_COMMAND")
                .context("--heater-command needs a heater-diagnostics build")?;
            ensure!(
                (0x2201_4000..0x2202_4000 - 8).contains(&mailbox),
                "the heater mailbox is outside its RAM window"
            );
        }
        let stream = match &options.stream_output {
            Some(path) => Some(BufWriter::new(
                File::create(path).with_context(|| format!("creating {}", path.display()))?,
            )),
            None => None,
        };
        let mut outgoing = VecDeque::new();
        for line in &options.send {
            outgoing.extend(line.bytes().chain(*b"\n"));
        }
        Ok(Self {
            probe,
            options,
            symbols,
            control,
            stop,
            input: (!options.no_input).then(spawn_stdin_reader),
            outgoing,
            stream,
            pending_stream: Vec::new(),
            trace: options.trace_output.as_ref().map(|_| Trace::default()),
            line_start: true,
        })
    }

    /// Monitor until Ctrl+C or `--seconds`. `session` may be an already open
    /// session (after flashing); otherwise the monitor attaches without reset.
    pub fn run(mut self, session: Option<Session>) -> Result<()> {
        let deadline = self
            .options
            .seconds
            .map(|s| Instant::now() + Duration::from_secs_f64(s));
        self.note(&format!("capture host monotonic={:.6}", host_monotonic()));
        let mut link = match session {
            Some(session) => Some(self.attach_rtt(session)?),
            None => None,
        };
        let mut actions_done = false;
        // Report one error per outage: a booting target fails in many ways.
        let mut waiting = false;
        let result = loop {
            if self.stop.load(Ordering::Relaxed) || deadline.is_some_and(|d| Instant::now() >= d) {
                break Ok(());
            }
            let Some(current) = link.as_mut() else {
                match open_session(self.probe).and_then(|s| self.attach_rtt(s)) {
                    Ok(attached) => {
                        if std::mem::take(&mut waiting) || actions_done {
                            self.note(&format!(
                                "reattached at host monotonic={:.6}",
                                host_monotonic()
                            ));
                        }
                        link = Some(attached);
                    }
                    Err(e) => {
                        if self.options.no_reconnect {
                            break Err(e);
                        }
                        if !waiting {
                            self.note(&format!("waiting for the target: {e:#}"));
                            waiting = true;
                        }
                        std::thread::sleep(RETRY);
                    }
                }
                continue;
            };
            if !actions_done {
                if let Err(e) = self.first_attach_actions(current) {
                    break Err(e);
                }
                actions_done = true;
            }
            let silence = self.options.silence_timeout;
            let result = self.poll(current).and_then(|()| {
                if silence > 0.0 && current.last_text.elapsed().as_secs_f64() > silence {
                    bail!("no RTT text for {silence} s");
                }
                Ok(())
            });
            if let Err(e) = result {
                if self.options.no_reconnect {
                    break Err(e);
                }
                self.note(&format!(
                    "connection lost at host monotonic={:.6}: {e:#}; reattaching",
                    host_monotonic()
                ));
                link = None;
                continue;
            }
            std::thread::sleep(POLL);
        };
        if let Some(current) = link.as_mut()
            && let Err(e) = self.poll(current)
        {
            self.note(&format!("final drain failed: {e:#}"));
        }
        self.finish()?;
        result
    }

    fn attach_rtt(&self, mut session: Session) -> Result<Link> {
        let deadline = Instant::now() + RTT_SETUP;
        loop {
            let mut core = session.core(0)?;
            let mut id = [0; 16];
            core.read(self.control, &mut id)?;
            if id == Rtt::RTT_ID {
                let target = RttTarget::from(&core);
                if let Ok(rtt) = Rtt::attach_at(&mut core, &target, self.control) {
                    drop(core);
                    return Ok(Link {
                        session,
                        rtt,
                        last_text: Instant::now(),
                    });
                }
            }
            if Instant::now() >= deadline {
                bail!(
                    "no RTT control block at {:#x}; use the exact ELF flashed on the target",
                    self.control
                );
            }
            drop(core);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn first_attach_actions(&mut self, link: &mut Link) -> Result<()> {
        if !self.outgoing.is_empty() && link.rtt.down_channel(0).is_none() {
            bail!("the flashed firmware has no RTT command channel");
        }
        if self.stream.is_some() && link.rtt.up_channel(1).is_none() {
            bail!("the flashed firmware has no RTT channel 1; use a pd-diagnostics build");
        }
        // Show what was logged before any command takes effect.
        self.poll(link)?;
        let mut core = link.session.core(0)?;
        if let Some(command) = self.options.heater_command {
            let mailbox = self.symbols.require("HEATER_TEST_COMMAND")?;
            ensure!(
                read_words(&mut core, mailbox, 1)?[0] == HEATER_MAILBOX_MAGIC,
                "heater mailbox ABI mismatch; use the exact flashed ELF"
            );
            self.note(&format!(
                "heater command={command} host monotonic={:.6}",
                host_monotonic()
            ));
            core.write_word_32(mailbox + 4, command)?;
        }
        if let Some(value) = self.options.verbose_heartbeat {
            core.write_word_32(self.symbols.require("PD_VERBOSE_HEARTBEAT")?, value)?;
            self.note(&format!("PD_VERBOSE_HEARTBEAT={value}"));
        }
        if let Some(command) = self.options.start_pd {
            self.note(&format!(
                "writing PD_START={command} at host monotonic={:.6}",
                host_monotonic()
            ));
            core.write_word_32(self.symbols.require("PD_START")?, command)?;
        }
        Ok(())
    }

    fn poll(&mut self, link: &mut Link) -> Result<()> {
        let mut core = link.session.core(0)?;
        if let Some(input) = &self.input {
            while let Ok(line) = input.try_recv() {
                self.outgoing.extend(line);
            }
        }
        if !self.outgoing.is_empty() {
            match link.rtt.down_channel(0) {
                Some(channel) => {
                    let written = channel.write(&mut core, self.outgoing.make_contiguous())?;
                    self.outgoing.drain(..written);
                }
                None => {
                    self.note("the firmware has no RTT down-channel; input dropped");
                    self.outgoing.clear();
                }
            }
        }
        if self.trace.is_some() {
            self.copy_trace(&mut core)?;
        }
        let mut buf = [0; 4096];
        if let Some(channel) = link.rtt.up_channel(0) {
            loop {
                let n = channel.read(&mut core, &mut buf)?;
                if n == 0 {
                    break;
                }
                link.last_text = Instant::now();
                // A reinitialising image can expose zeroed buffer bytes.
                let text: Vec<u8> = buf[..n].iter().copied().filter(|&b| b != 0).collect();
                self.print(&text);
            }
        }
        if self.stream.is_some()
            && let Some(channel) = link.rtt.up_channel(1)
        {
            loop {
                let n = channel.read(&mut core, &mut buf)?;
                if n == 0 {
                    break;
                }
                self.pending_stream.extend_from_slice(&buf[..n]);
            }
            self.decode_stream()?;
        }
        Ok(())
    }

    fn decode_stream(&mut self) -> Result<()> {
        let Some(stream) = self.stream.as_mut() else {
            return Ok(());
        };
        let (records, _) = self.pending_stream.as_chunks::<RECORD_LEN>();
        let consumed = records.len() * RECORD_LEN;
        for raw in records {
            let mut record = decode_record(raw, true);
            record
                .as_object_mut()
                .expect("record is an object")
                .insert("host_monotonic".into(), json!(host_monotonic()));
            serde_json::to_writer(&mut *stream, &record)?;
            stream.write_all(b"\n")?;
        }
        self.pending_stream.drain(..consumed);
        stream.flush()?;
        Ok(())
    }

    /// Copy new PD_TRACE records before a power reset can erase RAM. After a
    /// reboot the count restarts below the copied records and copying stops.
    fn copy_trace(&mut self, core: &mut Core<'_>) -> Result<()> {
        let trace = self.trace.as_mut().expect("trace enabled");
        let base = self.symbols.require("PD_TRACE")?;
        let count = read_words(core, self.symbols.require("PD_TRACE_COUNT")?, 1)?[0];
        trace.count = trace.count.max(count);
        let copied = trace.events.len();
        let n = (trace.count.min(TRACE_CAPACITY) as usize).saturating_sub(copied);
        if n == 0 {
            return Ok(());
        }
        let mut block = vec![0u8; n * RECORD_LEN];
        core.read(base + (copied * RECORD_LEN) as u64, &mut block)?;
        for raw in block.as_chunks::<RECORD_LEN>().0 {
            if u32::from_le_bytes(raw[4..8].try_into().unwrap()) == 0 {
                break;
            }
            let mut event = decode_record(raw, false);
            event
                .as_object_mut()
                .expect("record is an object")
                .insert("index".into(), json!(trace.events.len()));
            trace.events.push(event);
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        if let Some(stream) = self.stream.as_mut() {
            stream.flush()?;
        }
        if let (Some(trace), Some(path)) = (&self.trace, &self.options.trace_output) {
            let file =
                File::create(path).with_context(|| format!("creating {}", path.display()))?;
            serde_json::to_writer_pretty(
                file,
                &json!({"count": trace.count, "events": trace.events}),
            )?;
            self.note(&format!(
                "trace saved: {} of {} operations",
                trace.events.len(),
                trace.count
            ));
        }
        Ok(())
    }

    fn print(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(bytes);
        let _ = out.flush();
        self.line_start = bytes.ends_with(b"\n");
    }

    /// Host messages go to stdout too, so a redirected log keeps them in order.
    fn note(&mut self, message: &str) {
        let prefix = if self.line_start { "" } else { "\n" };
        self.print(format!("{prefix}[probe] {message}\n").as_bytes());
    }
}

/// Decode a pd-diagnostics record; the stream truncates data to its length.
fn decode_record(raw: &[u8; RECORD_LEN], truncate: bool) -> Value {
    let word = |i: usize| u32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap());
    let (start, end, meta) = (word(0), word(1), word(2));
    let length = (meta >> 17) & 8191;
    let data = &raw[12..RECORD_LEN];
    let data = if truncate {
        &data[..(length as usize).min(data.len())]
    } else {
        data
    };
    json!({
        "start_us": start,
        "end_us": end,
        "duration_us": end.wrapping_sub(start),
        "address": meta & 127,
        "register": (meta >> 8) & 255,
        "read": meta & (1 << 16) != 0,
        "length": length,
        "error": meta & (1 << 30) != 0,
        "cancelled": meta & (1 << 31) != 0,
        "hex": data.iter().map(|b| format!("{b:02x}")).collect::<String>(),
    })
}

fn spawn_stdin_reader() -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(mut line) = line else { break };
            line.push('\n');
            if tx.send(line.into_bytes()).is_err() {
                break;
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_cancelled_read_record() {
        let mut raw = [0u8; RECORD_LEN];
        raw[0..4].copy_from_slice(&0xffff_fff0u32.to_le_bytes());
        raw[4..8].copy_from_slice(&0x10u32.to_le_bytes());
        let meta: u32 = 0x22 | (0x43 << 8) | (1 << 16) | (3 << 17) | (1 << 31);
        raw[8..12].copy_from_slice(&meta.to_le_bytes());
        raw[12..16].copy_from_slice(&[0xa1, 0x61, 0x2c, 0x91]);
        let record = decode_record(&raw, true);
        assert_eq!(record["duration_us"], 0x20);
        assert_eq!(record["address"], 0x22);
        assert_eq!(record["register"], 0x43);
        assert_eq!(record["read"], true);
        assert_eq!(record["length"], 3);
        assert_eq!(record["error"], false);
        assert_eq!(record["cancelled"], true);
        assert_eq!(record["hex"], "a1612c");
        assert_eq!(
            decode_record(&raw, false)["hex"].as_str().unwrap().len(),
            64
        );
    }
}
