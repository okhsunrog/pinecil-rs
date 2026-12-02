"""Cargo runner for bootable BL706 flash ELFs and probe-rs RTT."""
from pathlib import Path
import os
import sys
from flash_image import write_prepared

elf = write_prepared(Path(sys.argv[1]))
# probe-rs defaults to block-if-full while attached. rtt-target writes inside a
# critical section, so a full buffer would spin with interrupts disabled; keep
# the firmware's NoBlockSkip.
args = ["probe-rs", "run", "--chip", "BL706", "--protocol", "jtag",
        "--speed", "1000", "--verify", "--rtt-channel-mode", "no-block-skip",
        str(elf), *sys.argv[2:]]
os.execvp(args[0], args)
