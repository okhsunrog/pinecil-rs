"""Cargo runner: prepare a bootable BL706 flash ELF, program it and monitor RTT.

Programming, reset and the RTT monitor use tools/probe (the probe-rs library),
which reattaches when the iron loses power, e.g. on a PD source reset.
Extra arguments go to `pinecil-probe run`, e.g. `cargo run -r -- --seconds 30`.
"""
from pathlib import Path
import sys
from flash_image import write_prepared
from probe import exec_probe

elf = Path(sys.argv[1])
flash_elf = write_prepared(elf)
exec_probe(["run", str(flash_elf), "--elf", str(elf), *sys.argv[2:]])
