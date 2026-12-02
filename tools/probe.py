"""Build and run the pinecil-probe host tool (tools/probe) with the project toolchain.

Usage: uv run --no-project tools/probe.py attach [ELF] [--send "pd status"] ...
"""
from pathlib import Path
import os
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def build() -> Path:
    """Build tools/probe for the host and return the binary path.

    The repository's .cargo/config.toml targets riscv32 with build-std, and
    Cargo merges its arrays, so it cannot be overridden. Cargo discovers config
    from the working directory: run it from / with the pinned toolchain.
    """
    sysroot = Path(subprocess.check_output(
        ["rustc", "--print", "sysroot"], cwd=ROOT, text=True).strip())
    host = next(line.split()[1] for line in subprocess.check_output(
        [sysroot / "bin" / "rustc", "-vV"], text=True).splitlines()
        if line.startswith("host:"))
    target_dir = ROOT / "target" / "probe"
    env = dict(os.environ, RUSTC=str(sysroot / "bin" / "rustc"))
    subprocess.run(
        # Release: probe-rs's JTAG encoding is too slow unoptimized to verify flash.
        [sysroot / "bin" / "cargo", "build", "--quiet", "--locked", "--release",
         "--manifest-path", ROOT / "tools" / "probe" / "Cargo.toml",
         "--target", host, "--target-dir", target_dir],
        cwd="/", env=env, check=True)
    return target_dir / host / "release" / "pinecil-probe"


def exec_probe(args: list[str]) -> None:
    binary = build()
    os.execv(binary, [str(binary), *args])


if __name__ == "__main__":
    exec_probe(sys.argv[1:])
