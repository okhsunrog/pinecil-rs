//! PD fault injection for testing bus analysers, such as a KM003C between the
//! source and the iron. Built only with the `pd-fault-injection` feature and
//! triggered by RTT commands.
//!
//! The wrapper races every receive against a queued fault, so the policy engine
//! keeps running. Raw frames go to the FUSB302B FIFO over a second handle on
//! the shared I2C bus.
use embassy_futures::select::{Either, select};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embedded_hal_async::i2c::I2c;
use usbpd_traits::{Driver, DriverRxError, DriverTxError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Hard Reset through Control3.SEND_HARD_RESET. The source answers by
    /// removing VBUS, which also powers the iron down.
    HardReset,
    /// Get_Source_Cap with four zero bytes where the CRC belongs.
    BadCrc,
    /// The Cable Reset ordered set (RST-1, Sync-1, RST-1, Sync-3). Only a DFP
    /// may send it; the source is expected to ignore it.
    CableReset,
}

pub static FAULT: Signal<CriticalSectionRawMutex, Fault> = Signal::new();

const FUSB302B_ADDRESS: u8 = 0x22;
const REG_FIFOS: u8 = 0x43;
// FUSB302B datasheet table 41: TX FIFO tokens.
const SYNC1: u8 = 0x12;
const SYNC2: u8 = 0x13;
const SYNC3: u8 = 0x1b;
const RESET1: u8 = 0x15;
const PACKSYM: u8 = 0x80;
const EOP: u8 = 0x14;
const TX_OFF: u8 = 0xfe;
const TX_ON: u8 = 0xa1;

/// Get_Source_Cap from a PD 3.0 sink/UFP, message ID 0, followed by a wrong
/// CRC packed as data: no JAM_CRC token, so the PHY appends none of its own.
const BAD_CRC_FRAME: [u8; 15] = [
    REG_FIFOS,
    SYNC1,
    SYNC1,
    SYNC1,
    SYNC2,
    PACKSYM | 6,
    0x87,
    0x00,
    0x00,
    0x00,
    0x00,
    0x00,
    EOP,
    TX_OFF,
    TX_ON,
];

const CABLE_RESET_FRAME: [u8; 7] = [REG_FIFOS, RESET1, SYNC1, RESET1, SYNC3, TX_OFF, TX_ON];

pub struct FaultDriver<D, B> {
    pub inner: D,
    pub bus: B,
}

impl<D: Driver, B: I2c> Driver for FaultDriver<D, B> {
    const HAS_AUTO_GOOD_CRC: bool = D::HAS_AUTO_GOOD_CRC;
    const HAS_AUTO_RETRY: bool = D::HAS_AUTO_RETRY;

    async fn wait_for_vbus(&mut self) {
        self.inner.wait_for_vbus().await;
    }

    async fn receive(&mut self, buffer: &mut [u8]) -> Result<usize, DriverRxError> {
        loop {
            let fault = match select(self.inner.receive(buffer), FAULT.wait()).await {
                Either::First(result) => return result,
                Either::Second(fault) => fault,
            };
            log::warn!("PD fault injection: {:?}", fault);
            match fault {
                Fault::HardReset => {
                    let result = self.inner.transmit_hard_reset().await;
                    log::warn!("PD fault injection: Hard Reset sent: {:?}", result);
                    // Hand the policy engine a reset so it restarts negotiation.
                    return Err(DriverRxError::HardReset);
                }
                Fault::BadCrc => {
                    let result = self.bus.write(FUSB302B_ADDRESS, &BAD_CRC_FRAME).await;
                    log::warn!(
                        "PD fault injection: bad-CRC frame written: {}",
                        result.is_ok()
                    );
                }
                Fault::CableReset => {
                    let result = self.bus.write(FUSB302B_ADDRESS, &CABLE_RESET_FRAME).await;
                    log::warn!(
                        "PD fault injection: Cable Reset written: {}",
                        result.is_ok()
                    );
                }
            }
        }
    }

    async fn transmit(&mut self, data: &[u8]) -> Result<(), DriverTxError> {
        self.inner.transmit(data).await
    }

    async fn transmit_hard_reset(&mut self) -> Result<(), DriverTxError> {
        self.inner.transmit_hard_reset().await
    }
}
