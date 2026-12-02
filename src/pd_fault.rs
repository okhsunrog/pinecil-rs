//! PD fault injection for testing bus analysers, such as a KM003C between the
//! source and the iron. Built only with the `pd-fault-injection` feature and
//! triggered by RTT commands.
//!
//! The wrapper races every receive against a queued fault, so the policy engine
//! keeps running. The signals come from the FUSB302B driver's own
//! `fault-injection` methods.
//!
//! A queued fault fires at the policy engine's next receive, which may be much
//! later (while waiting for VBUS, or before a `pd-manual-start` start), so the
//! heating interlock is checked again just before sending. Firing cancels the
//! pending receive; the driver keeps its events across cancellation between
//! I2C transactions, but a frame cancelled mid-read can leave the RX FIFO out
//! of step, as with any receive timeout.
use embassy_futures::select::{Either, select};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embedded_hal_async::i2c::I2c;
use fusb302b::{Fusb302b, InterruptPin, VbusDetect};
use usbpd_traits::{Driver, DriverRxError, DriverTxError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Hard Reset through Control3.SEND_HARD_RESET. The source answers by
    /// removing VBUS, which also powers the iron down.
    HardReset,
    /// Get_Source_Cap with its CRC inverted; sent three times (two retries).
    BadCrc,
    /// The Cable Reset ordered set. Only a DFP may send it; the source is
    /// expected to ignore it.
    CableReset,
}

impl Fault {
    /// RTT usage, appended to the `pd` commands.
    pub const HELP: &str = " | pd hardreset | pd badcrc | pd cablereset";

    /// Parse the argument of a `pd` RTT command.
    pub fn parse(argument: &str) -> Option<Self> {
        match argument {
            "hardreset" => Some(Self::HardReset),
            "badcrc" => Some(Self::BadCrc),
            "cablereset" => Some(Self::CableReset),
            _ => None,
        }
    }
}

static FAULT: Signal<CriticalSectionRawMutex, Fault> = Signal::new();

/// Queue a fault for the policy engine's next receive. A newer fault replaces
/// one that has not fired yet.
pub fn queue(fault: Fault) {
    if crate::control::heating_off() {
        FAULT.signal(fault);
        log::info!("PD fault queued: {:?}; fires at the next PD receive", fault);
    } else {
        log::warn!("PD fault rejected: switch heating OFF first");
    }
}

/// Get_Source_Cap from a PD 3.0 sink/UFP with message ID 0. The partner drops
/// it for its CRC, so neither field has to match the session.
const GET_SOURCE_CAP: [u8; 2] = [0x87, 0x00];

pub struct FaultDriver<B, E, V, I>(pub Fusb302b<B, E, V, I>)
where
    B: I2c<Error = E>,
    E: core::fmt::Debug;

impl<B, E, V, I> FaultDriver<B, E, V, I>
where
    B: I2c<Error = E> + 'static,
    E: core::fmt::Debug,
    V: VbusDetect,
    I: InterruptPin,
{
    /// Send one fault. Returns whether the policy engine must restart from
    /// the default contract.
    async fn inject(&mut self, fault: Fault) -> bool {
        if !crate::control::heating_off() {
            log::warn!("PD fault {:?} dropped: heating is ON", fault);
            return false;
        }
        log::warn!("PD fault injection: {:?}", fault);
        let result = match fault {
            Fault::HardReset => self.0.transmit_hard_reset().await,
            Fault::BadCrc => self.0.transmit_with_corrupt_crc(&GET_SOURCE_CAP).await,
            Fault::CableReset => self.0.transmit_cable_reset().await,
        };
        log::warn!("PD fault injection: {:?} -> {:?}", fault, result);
        // Our own Hard Reset went out, or the partner sent one meanwhile. A
        // Hard Reset that failed to send leaves the contract in place.
        matches!(
            (fault, result),
            (Fault::HardReset, Ok(())) | (_, Err(DriverTxError::HardReset))
        )
    }
}

impl<B, E, V, I> Driver for FaultDriver<B, E, V, I>
where
    B: I2c<Error = E> + 'static,
    E: core::fmt::Debug,
    V: VbusDetect,
    I: InterruptPin,
{
    const HAS_AUTO_GOOD_CRC: bool = <Fusb302b<B, E, V, I> as Driver>::HAS_AUTO_GOOD_CRC;
    const HAS_AUTO_RETRY: bool = <Fusb302b<B, E, V, I> as Driver>::HAS_AUTO_RETRY;

    async fn wait_for_vbus(&mut self) {
        self.0.wait_for_vbus().await;
    }

    async fn receive(&mut self, buffer: &mut [u8]) -> Result<usize, DriverRxError> {
        loop {
            match select(self.0.receive(buffer), FAULT.wait()).await {
                Either::First(result) => return result,
                Either::Second(fault) => {
                    if self.inject(fault).await {
                        return Err(DriverRxError::HardReset);
                    }
                }
            }
        }
    }

    async fn transmit(&mut self, data: &[u8]) -> Result<(), DriverTxError> {
        self.0.transmit(data).await
    }

    async fn transmit_hard_reset(&mut self) -> Result<(), DriverTxError> {
        self.0.transmit_hard_reset().await
    }
}
