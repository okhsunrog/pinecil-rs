//! Freeze and save the BLE flight recorder (ble-diagnostics builds).
//!
//! RAM is read through system-bus access with the core running. MMIO is read
//! only with the core halted and through the program buffer: system-bus reads
//! of these blocks can wedge the bus (see docs/ble-forensics.md).
use crate::link::{ProbeOptions, Symbols, open_session, read_words};
use anyhow::{Context, Result, ensure};
use probe_rs::{
    MemoryInterface, RegisterId,
    architecture::riscv::communication_interface::{MemoryAccessMethod, RiscvBusAccess},
};
use serde_json::{Map, Value, json};
use std::{path::Path, time::Duration};

const RECORDS: u32 = 240;
const RECORD_WORDS: usize = 8;
const RAM_STRUCTS: [(&str, usize); 5] = [
    ("ea_env", 8),
    ("rwip_env", 4),
    ("lld_evt_env", 11),
    ("ble_ke_env", 9),
    ("ble_ke_event_env", 12),
];
const MMIO_WORDS: [u64; 8] = [
    0x2800_0000,
    0x2800_000C,
    0x2800_0010,
    0x2800_0014,
    0x2800_001C,
    0x2800_0020,
    0x2800_0030,
    0x2800_00F8,
];
const MMIO_BYTES: [u64; 2] = [0x0280_0048, 0x0280_0448];
const REGISTERS: [(&str, u16); 7] = [
    ("pc", 0x7b1), // dpc
    ("ra", 0x1001),
    ("sp", 0x1002),
    ("mstatus", 0x300),
    ("mcause", 0x342),
    ("mepc", 0x341),
    ("mtval", 0x343),
];

pub fn run(probe: &ProbeOptions, elf: &Path, output: &Path) -> Result<()> {
    let symbols = Symbols::load(elf)?;
    let base = symbols.require("BLE_FLIGHT_RECORDER")?;
    let end = base + 32 + u64::from(RECORDS) * 32;
    ensure!(
        [(0x2202_2000, 0x2202_4000), (0x2202_a000, 0x2202_e000)]
            .iter()
            .any(|&(lo, hi)| lo <= base && end <= hi),
        "BLE_FLIGHT_RECORDER at {base:#x} is outside the known recorder partitions"
    );
    let mut session = open_session(probe)?;
    {
        let mut riscv = session.get_riscv_interface(0)?;
        let access = riscv.memory_access_config();
        for width in [RiscvBusAccess::A8, RiscvBusAccess::A32] {
            for range in [0x2800_0000..0x2800_0100, 0x0280_0000..0x0280_0500] {
                access.set_region_override(width, range, MemoryAccessMethod::ProgramBuffer);
            }
        }
    }
    let mut core = session.core(0)?;

    core.write_word_32(base + 8, 1)?; // freeze the recorder
    let header = read_words(&mut core, base, 8)?;
    let newest = header[1];
    let mut records = Vec::new();
    for n in newest.saturating_sub(RECORDS)..newest {
        let address = base + 32 + u64::from(n % RECORDS) * 32;
        let mut record = vec![json!(n)];
        record.extend(
            read_words(&mut core, address, RECORD_WORDS)?
                .into_iter()
                .map(Value::from),
        );
        records.push(Value::Array(record));
    }
    let mut ram = Map::new();
    for (name, count) in RAM_STRUCTS {
        let address = symbols.require(name)?;
        ram.insert(
            name.into(),
            json!({"address": address, "words": read_words(&mut core, address, count)?}),
        );
    }

    core.halt(Duration::from_millis(500))
        .context("halting the core")?;
    let halted = (|| -> Result<(Map<String, Value>, Map<String, Value>)> {
        let mut registers = Map::new();
        for (name, id) in REGISTERS {
            let value: u32 = core.read_core_reg(RegisterId(id))?;
            registers.insert(name.into(), json!(value));
        }
        let mut mmio = Map::new();
        for address in MMIO_WORDS {
            mmio.insert(format!("{address:#x}"), json!(core.read_word_32(address)?));
        }
        for address in MMIO_BYTES {
            mmio.insert(format!("{address:#x}"), json!(core.read_word_8(address)?));
        }
        Ok((registers, mmio))
    })();
    let resumed = core.run();
    let (registers, mmio) = halted?;
    resumed.context("resuming the core")?;

    let result = json!({
        "header": header,
        "records": records,
        "ram": ram,
        "registers": registers,
        "mmio": mmio,
    });
    std::fs::write(output, serde_json::to_string_pretty(&result)?)
        .with_context(|| format!("writing {}", output.display()))?;
    let mut summary = result;
    summary.as_object_mut().expect("object").remove("records");
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(())
}
