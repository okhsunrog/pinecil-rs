# pinecil-rs

[![CI](https://github.com/okhsunrog/pinecil-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/okhsunrog/pinecil-rs/actions/workflows/ci.yml)

Rust 2024 / Embassy firmware for **Pinecil V2**, powered by the Bouffalo BL706.
The firmware boots from SPI flash, executes code through XIP, uses the
single-precision hardware FPU, and exposes logs over RTT through JTAG.

The default firmware runs BLE alongside the UI, measurements and USB-PD.
It uses the official peripheral-only controller without FreeRTOS, with an
Embassy worker and Trouble. See [BLE setup, GATT test and limits](docs/ble.md).

The current application includes:

- A 96×16 OLED UI using async [`ssd1306`](https://crates.io/crates/ssd1306)
  and [`embedded-graphics`](https://crates.io/crates/embedded-graphics).
- Async GPIO buttons with Embassy debounce and hold timers.
- SC7A20 accelerometer acquisition through [`sc7a20-dd`](https://github.com/okhsunrog/sc7a20-dd),
  automatic 180-degree display rotation and movement/idle timestamps.
- BLE advertising and a read/write/notify counter service. Application settings
  and telemetry are not yet mapped to GATT characteristics.
- ADC estimates of input voltage, handle temperature and tip
  temperature, with raw counts and faults logged over RTT.
- Tip-resistance probing and a separate temperature/power controller, with
  timer-limited heater bursts, latched faults and a watchdog. Power is limited
  by the PD contract and the 75% heating window (about 48 W at 20 V and 95 W
  at 28 V with a 6.2 Ω cartridge); the maximum setpoint is 350 C.
  The initial setpoint is 150 C; every boot starts with heating OFF.
- USB-PD sink negotiation through [`fusb302b`](https://github.com/okhsunrog/fusb302b)
  and [`usbpd`](https://github.com/elagil/usbpd): fixed SPR up to 20 V, then, with
  the `epr` feature, EPR up to 28 V when offered. Requests use the offered
  current up to 5 A; a source offers more than 3 A only with a 5 A cable.
  Cartridge resistance determines the highest voltage whose on-window current
  (nominal voltage / R, without reserve) fits the contract; insufficient offers
  fall back to a lower voltage or idle 5 V.
- A Cargo runner that prepares the boot header, programs flash with readback
  verification, resets the core and attaches RTT.

**Heating starts OFF after every boot.** Holding both buttons for one second
on the main screen requests heating; pressing both again stops it. Sensor values are nominal
estimates, not independently calibrated hot-tip temperatures. See the
[heater design, interlocks and qualification status](docs/heating.md).
Flashing this project replaces the firmware already installed on the iron,
including IronOS. The earlier BLE/PD validation was performed with heating off.

PD runs on a software interrupt executor, preempting UI work while I2C
interrupts can preempt PD. This addresses the missed EPR response deadlines
seen with the earlier shared thread executor. Hardware measurements and the
remaining recoverable OLED FIFO fault are documented in the
[timing investigation](docs/pd-scheduling.md).

Radio IRQ72 preempts thread tasks; the BLE controller worker and Trouble host run
on the thread executor. RF calibration finishes before ADC/I2C initialization
and before PD takes ownership of software IRQ3.

Application state and input handling run independently of OLED drawing and
recovery. PD and application snapshots use multi-reader watches; a busy display
receives the latest state without blocking input processing. See the
[task ownership and state flow](docs/architecture.md).

## Development hardware

The maintainer uses a **Raspberry Pi Pico (RP2040) as the JTAG debug probe**.
The tested setup consists of:

- A Pinecil V2 / BL706.
- The [PINECIL Break Out Board](https://pine64.com/product/pinecil-break-out-board/),
  which exposes the iron's JTAG signals. This adapter is required for the
  documented external connection; see also the
  [PINE64 development documentation](https://pine64.org/documentation/Pinecil/_full/).
- A Pico running the [Grapple Probe Pico port](https://github.com/okhsunrog/grapple-probe/tree/port/raspberry-pi-pico),
  plus jumper wires and a USB cable to the development computer.
- A USB-C power source and cable for the Pinecil, connected through the breakout
  board. A non-EPR 5 V USB source is convenient for flashing and debugging.
- For PD testing, a suitable charger and cable. Testing 28 V requires an
  EPR-capable source and cable.

A [KM003C](https://github.com/okhsunrog/km003c-rs) was used to record PD traffic
and voltage during bring-up; it is optional for normal development.

### Pico firmware and JTAG wiring

Build the port's **`pico`** binary, convert it to UF2, and copy it to the Pico's
RPI-RP2 volume while in BOOTSEL mode. The complete commands are in the
[Pico port instructions](https://github.com/okhsunrog/grapple-probe/blob/29bf9c12285c2d6a261319ce7e48338604f9ad18/grapple-probe-firmware/Readme.md#raspberry-pi-pico-rp2040);
that [revision](https://github.com/okhsunrog/grapple-probe/commit/29bf9c12285c2d6a261319ce7e48338604f9ad18)
was used for hardware validation.

Connect the breakout board to the Pico as follows. GP numbers are Pico GPIO
labels, not physical header pin numbers.

| Pinecil breakout signal | Pico GPIO | Purpose |
|---|---|---|
| JTMS | GP14 | JTAG state control |
| JTCK | GP19 | JTAG clock |
| JTDI | GP18 | Data from probe to target |
| JTDO | GP21 | Data from target to probe |
| NJTRST | GP15 | JTAG TAP reset |
| GND | GND | Common ground |

The Pico connects to the computer over USB as a CMSIS-DAP v2 probe. The Pinecil
gets power through its own USB-C connection; this setup connects only JTAG
signals and ground to the Pico. The Pico port uses direct **3.3 V GPIO**.
NJTRST resets the JTAG TAP; the tested wiring has no separate target nRESET.
Pico GP16 is unused here, and GP20 is reserved by the probe firmware and left
unconnected. The runner uses **JTAG at 1 MHz**.

RTT logs travel over the same JTAG connection. UART wiring is unnecessary.

## Build from a standalone clone

Cargo fetches the HAL, PAC and SC7A20 driver from public Git repositories and
[`fusb302b 0.2.0`](https://crates.io/crates/fusb302b/0.2.0) from crates.io.
Every Git dependency is pinned to a revision, and `Cargo.lock` is committed.
Only this repository needs to be cloned; the build does not use sibling
checkouts or local path overrides.

```sh
git clone https://github.com/okhsunrog/pinecil-rs.git
cd pinecil-rs
```

### With Nix

The [development shell](flake.nix) supplies the pinned Rust toolchain, Python,
uv, Git, GNU binutils, LLVM and OpenOCD (optional, for GDB with
[tools/pinecil-v2.cfg](tools/pinecil-v2.cfg)):

```sh
nix develop
cargo build --release --locked
```

### With rustup

Install [Rust through rustup](https://rustup.rs/),
[`uv`](https://docs.astral.sh/uv/getting-started/installation/) and Git, then run:

```sh
rustup show active-toolchain
cargo build --release --locked
```

rustup reads [rust-toolchain.toml](rust-toolchain.toml) and installs the pinned
nightly with `rust-src`, rustfmt, Clippy and LLVM tools. Cargo builds `core`
from source for the tier-3 `riscv32imfc-unknown-none-elf` target. There is no
separate `rustup target add` step for IMFC.

Building and running the offline checks does not require a probe or Pinecil.

## Host debug tool

[`tools/probe`](tools/probe) (`pinecil-probe`) flashes, restarts and monitors
the iron through the probe-rs library. BL702/BL704/BL706 support, including
BL706 flash programming and reset, is upstream since
[probe-rs#4828](https://github.com/probe-rs/probe-rs/pull/4828). Until a release
contains it, the tool builds against upstream master, with the tested commit
pinned in [Cargo.lock](tools/probe/Cargo.lock).
The flash algorithm restores the embedded-flash MISO input gate if firmware
disabled it, allowing recovery through JTAG without manually entering ROM; its
source is [bl706-flash-algorithm](https://github.com/okhsunrog/bl706-flash-algorithm).
[`tools/probe.py`](tools/probe.py) builds the tool with the project toolchain on
first use; no separate install is needed. On Linux, set up USB permissions using
the [probe-rs udev instructions](https://probe.rs/docs/getting-started/probe-setup/#linux-udev-rules).

The probe-rs CLI remains useful for `probe-rs list`, `info` or `gdb`, but the
workflows below do not need it. Until a release includes BL70x support, install
it from upstream master; afterwards a plain `cargo install probe-rs-tools` does:

```sh
cargo install --locked --git https://github.com/probe-rs/probe-rs probe-rs-tools
```

## Flash and read RTT logs

With the Pico connected to the computer, the JTAG wires connected and the
Pinecil powered, run:

```sh
cargo run --release --locked
```

The [Cargo runner](tools/run.py) prepares a bootable `.flash.elf`, then
`pinecil-probe run` writes and verifies it, restarts the core and monitors RTT.
The monitor reattaches whenever the connection drops, e.g. when a PD source
resets VBUS, and keeps printing the new boot's logs. A restarted MCU finds the
source still in its previous contract, which does not resend its capabilities;
after the 465 ms wait the firmware sends Soft_Reset instead of a Hard Reset, so
the source renegotiates without removing VBUS and flashing does not power-cycle
the iron. Arguments after `--` go to
the monitor, e.g. `cargo run --release --locked -- --seconds 30`.
Code and constants execute directly from mapped flash. Only startup/trap code,
the vector table and initialized data are copied into RAM. The image persists
across power loss and boots without holding a button.

Run the same command again to install the next build. The normal JTAG workflow
does not require the ROM USB bootloader or a button press.

EPR is off by default while the iron is mostly used for development. On an
active **EPR** contract, halting the CPU also stops the PD KeepAlive task, and
the source can then reset VBUS and interrupt a debug or flash operation. The
default build neither advertises nor enters EPR; fixed SPR contracts need no
periodic KeepAlive. Cartridge-aware current limits still apply: a 6.2 Ω
cartridge needs about 3.23 A at 20 V, so it gets 20 V from 20 V / 3.25 A or
5 A offers and 15 V from a 20 V / 3 A one. Build with `cargo run --release
--locked --features epr` to negotiate 28 V, or add `"epr"` to the `default`
features in `Cargo.toml` to make it the default again; the EPR code is always
compiled and tested.

A build cannot change the image already running: an iron on an EPR contract
with an EPR build installed should be flashed from a non-EPR 5 V USB source, or
leave EPR first with `pd spr` (below). The diagnostic
`pd-manual-start` feature leaves PD disabled after boot until explicitly started
through the debugger; see [the EPR bring-up notes](docs/epr-bringup.md).

The firmware accepts `pd spr\n`, `pd status\n` and `motion status\n` on RTT
down-channel 0. The motion command reports raw XYZ, the last stable orientation,
sample time and idle duration; stale or unavailable samples have no idle duration.
`pd spr` requires heating OFF, latches SPR preference until reset, requests an
SPR PDO using EPR framing while still in EPR, waits for PS_RDY, then sends
EPR_Mode(Exit). Only after normal SPR negotiation completes does it log
`PD SPR ready: EPR inactive` and report `spr_ready=true`. Match that complete
readiness message when automating a halt. A queued command or reduced VBUS
alone does not confirm EPR exit. Rejected/pending power requests never authorize
Exit. Builds with `epr` prefer EPR at every boot; the default build fixes SPR
preference at boot.

A build with `--features pd-fault-injection` also accepts `pd hardreset`,
`pd badcrc` and `pd cablereset`, with heating OFF. They put a Hard Reset, a
Get_Source_Cap frame with an inverted CRC (three times, with the hardware
retries), or the Cable Reset ordered set on the bus, through the `fusb302b`
`fault-injection` methods, for testing PD analysers such as a KM003C between the
source and the iron. A queued fault fires at the policy engine's next receive
and is dropped if heating has been switched on by then. A Hard Reset makes the
source remove VBUS, which powers the iron down.

The monitor forwards every stdin line to the down-channel with a trailing
newline, from a terminal or a pipe; `--send LINE` sends one once attached.
To monitor the running image without flashing, halting or resetting it, or to
restart it first with `--reset`:

```sh
uv run --no-project tools/probe.py attach --send "pd status" --seconds 3
uv run --no-project tools/probe.py attach --reset
```

`attach` defaults to `target/riscv32imfc-unknown-none-elf/release/pinecil-rs`;
pass another ELF as its argument. Host notes such as `[probe] reattached ...`
go to stdout with the logs, with CLOCK_MONOTONIC stamps (Python's
`time.monotonic()`) for correlation with other recorders.

Use the exact flashed ELF. Older images have no RTT down-channel and the tool
rejects them before writing a command. This command path has passed software
checks and has completed a hardware 28 V EPR → 15 V SPR transition. See the
[runtime PD hardware record](docs/pd-runtime-hardware.md). Installing it cannot
add a command to an older running image. It is a power-policy command, not a
Pinecil ROM-loader entry command; the KM003C `loader` command targets the meter.

For intermittent PD faults, build with `--features pd-diagnostics`. PD starts
automatically, while RTT channel 1 carries fixed 44-byte binary records of FIFO
transactions, I2C errors and cancelled operations. Channel 0 retains text logs.
Both channels use `NoBlockSkip`; an absent reader cannot block the firmware,
and `pinecil-probe` leaves the modes alone. (The probe-rs CLI switches attached
channels to `block-if-full` unless given `--rtt-channel-mode no-block-skip`.)
Capture both channels without resetting the target:

```sh
uv run --no-project tools/probe.py attach --seconds 300 \
  --stream-output pd-i2c.jsonl > pd-rtt.log
```

The trace captures at most 32 data bytes per transaction. A cancelled bus future
does not prove that the slave's FIFO position was preserved; correlate the trace
with a PD sniffer and a voltage time series. `pd-manual-start` also enables this
diagnostic transport.

CPU timing records use address zero; stages are documented in
[the timing investigation](docs/pd-scheduling.md). On a stable 5 V source,
`--verbose-heartbeat 1` temporarily enables the old verbose heartbeat for
profiling; restore the ordinary short log with `--verbose-heartbeat 0`.

To prepare a bootable ELF without accessing hardware:

```sh
uv run --no-project tools/flash_image.py \
  target/riscv32imfc-unknown-none-elf/release/pinecil-rs
```

This writes `target/riscv32imfc-unknown-none-elf/release/pinecil-rs.flash.elf`.
The ordinary ELF remains available for symbols and RTT decoding.

## Controls and display

The settings controls follow [IronOS](https://ralim.github.io/IronOS/Menu/#settings-mode):
`-` advances to the next item, `+` opens a category or cycles the selected value,
and pressing both buttons returns one level. Passing the last item also returns
one level. Values change immediately; no separate editor or confirmation is
needed, except for restoring defaults.

The root categories are SOLDERING (setpoint), DISPLAY (brightness, rotation),
and ADVANCED (restore defaults). Setting screens show a short two-line label,
a larger value on the right and a position indicator along the right edge.
Only settings implemented by this firmware are listed.

| Input | Main screen | Settings |
|---|---|---|
| Short `-` while OFF | Open settings | Advance to the next item; passing the last returns to the parent |
| Short `+` | Open temperature adjustment without starting heat | Open a category or cycle the setting value |
| Hold `+` | Open temperature adjustment | Repeat the selected action |
| Hold `-` | Open measurements | Advance repeatedly through items and back to the main screen |
| Press both | Stop heating | Stop heating and return one level |
| Hold both for 1 s, begun on Main while OFF | Request heating | Return without starting heat |

Holding a button repeats after 700 ms, initially every 200 ms and then every
100 ms after two seconds. On the separate temperature screen, `+` / `-` change
the setpoint by 5 °C within 150–350 °C; both buttons return to Main. While
heating, either short button opens that adjustment screen. Starting heating
still requires a deliberate two-button hold on Main; adopting the settings
controls does not adopt IronOS's single-button heating start.

For example: from Main while OFF, press `-` twice to select DISPLAY, then `+`
to open BRIGHTNESS. Each `+` cycles through levels 1–4; `-` advances to ROTATION.
Press both to return to DISPLAY, then both again to return to Main.

Changes are applied to the current settings immediately. Flash persistence waits
until the settings menu is closed, edits have settled and the storage safety
conditions are satisfied. Unplugging before saving loses those changes.
RESTORE DEFAULTS asks for `+ YES / - NO`; confirmation restores 150 °C,
brightness 2 and AUTO and stops heating.

The measurements page shows `IN` (ADC input-voltage estimate), `H` (handle
temperature) and `TIP` (tip-temperature estimate). Short presses do not change
settings on that page. Saturated/invalid sensors show an error instead of a
stale temperature. See [conversion details and validation status](docs/measurements.md).

Rotation defaults to AUTO. The SC7A20 is sampled asynchronously at 25 Hz in
high-resolution ±2 g mode, sharing the 300 kHz bus with OLED and FUSB302B.
A low-pass filter, a raw-count deadband and a 400 ms confirmation period prevent
brief rolls from flipping the display. Flat/vertical poses retain the last
orientation. RIGHT/LEFT override the sensor; settings are persisted when a safe storage window is available (see [Persistent settings](#persistent-settings)).
If acquisition fails, the display retains its last stable orientation and the
task retries every two seconds without blocking the UI. Movement/idle data is
available in application snapshots, but automatic sleep/wake is not implemented
and movement never turns heating on.

The footer shows PD status, such as `PD 28V 5.0A`, or menu controls. A moving
square indicates ongoing UI updates. The displayed current is the negotiated
limit, not measured load current. `ON` / `REG` indicate heating/regulation;
`ERR` indicates a latched controller fault. The heater badge is shown on the
main and measurements pages; menus use the full header width. Opening a menu
keeps the current heating request; use both buttons to stop from any page.
Heating can only be started from the main screen. After a fault, switch OFF before restarting.

The full addressable panel is **96×16 pixels**, with a 192-byte framebuffer.
The main-screen header uses 6×10 glyphs with blank padding clipped to eight rows;
the footer uses a 5×8 font in the other eight rows. Settings use two 5×8 label
lines beside a larger 7×13 value. The controller's larger RAM
does not add physical pixels. See the
[panel drawing](https://files.pine64.org/doc/datasheet/pinecil/1810010328_UG-Univision-Semicon-UG-9616TSWCG02_C88335.pdf)
and [PINE64 specifications](https://pine64.org/documentation/Pinecil/_full/#specifications).

## CPU target, atomics and memory layout

The default target is **`riscv32imfc-unknown-none-elf`**, with the `ilp32f` ABI.
F32 operations use the hardware FPU; the D extension and hardware f64 operations
are excluded. The HAL enables floating-point state before entering Rust and
preserves all 32 floating-point registers plus `fcsr` across interrupts.
XIP and FPU/interrupt-context checks have run on the physical BL706; see
[hardware validation](docs/validation.md).

### Why the A extension is excluded

The observed `misa` advertises A, but that bit alone does not establish that
the chip's memory bus supports the atomic operations Rust can generate.
A [Bouffalo discussion about the related BL702](https://bbs.bouffalolab.com/d/133-atomic-memory-operations)
reports AMO access faults on RAM despite `misa.A`; the reply confirms the bus
limitation. Rust atomic read-modify-write and compare/exchange operations can
emit AMO or LR/SC instructions when compiling for a target with A.

This firmware therefore uses an IMFC target that excludes A, with
`portable-atomic` falling back to interrupt-masking critical sections on the
single hart. The ELF audit rejects A instructions in the application and
hardware-check example. This is a conservative target choice: LR/SC and AMO
have **not** been validated on this BL706. The
[HAL atomic investigation](https://github.com/okhsunrog/bl706-embassy/blob/27de879918f48f4c95131da8afe81dc894e3551b/docs/atomics.md)
records the evidence, limitations and isolated test procedure.

### Flash and RAM

| Region | Use |
|---|---|
| Physical flash offset `0x0000` | ROM boot header with CRC/hash fields |
| Physical flash offset `0x1000` | Application payload |
| XIP at `0x23000000` | Application code and read-only data |
| ITCM `0x22014000..0x22020000` | Startup, trap/vector sections, urgent BLE code and the first data/BSS portion |
| Lower OCRAM `0x22020000..0x22024000` | Remaining data/BSS |
| OCRAM `0x22024000..0x22028000` | Reserved RF calibration scratch |
| OCRAM `0x22028000..0x2202a000` | 8 KiB stack |
| OCRAM `0x2202a000..0x2202e000` | Optional diagnostic trace buffers |
| OCRAM `0x2202e000..0x22030000` | BLE exchange memory |

The application owns [pinecil-ble.x](pinecil-ble.x), the board setup, UI/PD policy,
Cargo runner and [boot-header preparation](tools/flash_image.py). The boot header
selects Dual Output reads (1-1-2, command `0x3B`) and disables cache burst wrap,
matching the mode in this board's stock header. After conservative ROM startup,
the firmware selects a 144 MHz CPU, 72 MHz bus and 48 MHz flash clock.
See [clock configuration and hardware checks](docs/clocks.md) for the sources,
transition sequence and validation scope.
The optional build without BLE uses [pinecil.x](pinecil.x) and the original
OCRAM layout: `cargo run --release --no-default-features --features fpu`.

## Pinned firmware dependencies

| Component | Source and validated revision | Role |
|---|---|---|
| `bl706-hal` / `bl706-pac` / `bl706-ble` | [bl706-embassy](https://github.com/okhsunrog/bl706-embassy), [synchronized timer counter revision](https://github.com/okhsunrog/bl706-embassy/commit/0362b12961ae3b208c508d9e8496c0bcd2791ac0) | Startup, interrupts, FPU context, peripherals, radio controller and Embassy integration |
| `fusb302b` | [0.2.0 on crates.io](https://crates.io/crates/fusb302b/0.2.0), [release source](https://github.com/okhsunrog/fusb302b/tree/v0.2.0) | Async FUSB302B PD PHY |
| `usbpd` / `usbpd-traits` | [official 3.1.0 revision](https://github.com/elagil/usbpd/commit/b1f0bb9720e362039ac5e5a511199c828da26c04) | PD policy engine, including EPR |

The `usbpd-traits` registry patch points to the same Git revision as the policy
engine, so the driver and engine share one traits package. The exact sources
are declared in [Cargo.toml](Cargo.toml) and recorded in [Cargo.lock](Cargo.lock).

## Board peripherals

| Peripheral | BL706 connection |
|---|---|
| OLED | I²C `0x3c`, reset GPIO3 active low |
| Shared I²C | GPIO10 SCL / GPIO11 SDA, AF6, nominal 300 kHz |
| FUSB302B | I²C `0x22`, INT_N GPIO16 active low |
| SC7A20 | I²C `0x18`, WHO_AM_I `0x11`; sampled by a thread task, no GPIO IRQ required |
| Buttons | `+` GPIO25 / `-` GPIO28, active high with pull-downs |
| Heater drive | GPIO21 / PWM1, timer-limited carrier bursts; OFF at boot |
| Cartridge probe | GPIO24, off/on/off resistance sensing with heating stopped |

The I²C setup enables SCL synchronization and a one-cycle deglitch filter.
Pinecil leaves the FUSB302B VBUS sense pin disconnected; the integration uses
the driver's external-detector constructor. The shared-bus and IRQ handling
are described in the [board/PD audit](docs/pd-audit.md).

## Checks and CI

Run the same hardware-independent checks used by
[GitHub Actions](.github/workflows/ci.yml):

```sh
bash tools/check.sh
```

This verifies that dependency resolution uses only Git/registry sources, checks
formatting, runs host UI/power tests, builds the release firmware and
hardware-check example, runs Clippy, audits XIP layout/ABI/FPU context and the
absence of A instructions, and tests boot-header generation/rejection.

CI runs on pushes, pull requests and manual dispatch from a standalone checkout.
Successful runs publish the symbol ELF and prepared flash ELF as the
`pinecil-rs-firmware` artifact. CI does not execute the firmware on hardware.

For a physical XIP/FPU test:

```sh
cargo run --release --locked --example hardware-check
```

It checks mapped code, a 32 KiB flash constant, initialized data, f32 arithmetic,
all FPRs/`fcsr` and concurrent Embassy timer interrupts. It replaces the UI image;
run `cargo run --release --locked` afterwards to reinstall the application.

Hardware results and diagnostic history:

- [Flash, OLED, buttons, XIP and FPU validation](docs/validation.md).
- [Board schematic / IronOS comparison and SPR bring-up](docs/pd-audit.md).
- [28 V EPR traces, timing and I²C cancellation investigation](docs/epr-bringup.md).

- [Combined BLE, UI, measurements and 28 V EPR validation](docs/ble-integration.md).
- [Heater control and qualification](docs/heating.md).

The default BLE image and standalone example are built, linted and audited in CI. Hardware GATT tests
require a connected Pinecil and a Bluetooth adapter and are run separately.

## Persistent settings

Setpoint, display brightness and rotation are stored together using
[`sequential-storage`](https://docs.rs/sequential-storage/8.0.2/) and a versioned
Postcard record. A small RAM cache tracks four pages and the single settings key. Heating enable is never saved: every boot starts **OFF**.
Changes are coalesced and saved 1.5 seconds after the last edit. Ordinary
telemetry updates do not write flash, and returning to the saved values avoids
a write. Unknown schemas or invalid records use defaults with writes disabled.

The BL706 HAL's ROM-backed XIP flash handle performs the actual operations.
Flash cannot be read while programming/erasing; each physical operation masks
interrupts. Consequently saves wait until heating is OFF, a stable SPR contract
is active (at most 20 V), and there is no BLE connection. BLE advertising is
stopped with an HCI acknowledgement, then resumed after saving. Settings edited
in EPR remain pending until `pd spr` completes; the firmware does not silently
change the power policy. Pending settings are lost if power is removed before
saving. `settings status` over RTT reports the active and saved snapshots,
phase, physical operation counts and maximum observed duration.

`flash-layout.toml` reserves physical offsets **0xF8000..0xFC000** (four 4 KiB
sectors). Both the linker and image builder reject firmware overlapping this
partition. The last 16 KiB remain untouched, including the stock settings area.
Normal `cargo run --release` programming preserves the settings partition;
a whole-chip erase does not. This layout is intended for the validated 1 MiB
MX25L8006 device, not arbitrary BL706 boards.

RTT commands also accept `settings temp 175`, `settings bright 3`,
`settings rotate auto` (or `right`/`left`), and `settings defaults`. These use
the application's command queue and never enable heating.

Hardware validation on Pinecil V2 covered 1800 consecutive saves with six
physical sector erases, a running 500 ms watchdog and concurrent UI/ADC/PD.
The cached run took 3.60 s; the largest observed program/erase calls were
1.335 ms / 52.934 ms. KM003C captured 890 measurements over 20 s at
14.979–14.987 V with no PD Reset. Three BLE connect/read/write/notify cycles
also passed; an edit made while connected stayed pending and was saved after
disconnection. EPR deferral and saving after a confirmed exit to SPR were
checked separately. Heating remained OFF. Power-cut recovery during record
writes and page migration is covered by the host fault-injection tests.
