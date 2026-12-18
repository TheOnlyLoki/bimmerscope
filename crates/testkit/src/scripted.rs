//! An `Interface` wrapper whose handler may answer requests itself, with
//! answers that depend on state (how often a value was asked, whether the
//! faults were cleared). What the handler leaves alone goes to the inner
//! interface, usually a `SimInterface`.

use best::Interface;
use best::iface::IfResult;

use crate::script::{TESTER, checksum, frame};

/// Telegram of an answer from `ecu` with `data`, checksum included, as
/// `transmit_data` returns it for BMW-FAST.
pub fn answer(ecu: u8, data: &[u8]) -> Vec<u8> {
    let mut t = frame(TESTER, ecu, data);
    t.push(checksum(&t));
    t
}

/// Target address and data of a BMW-FAST request (format byte with the length,
/// or the extra length byte). `None` if the telegram is too short for that.
pub fn request_parts(t: &[u8]) -> Option<(u8, &[u8])> {
    let (head, len) = match t.first()? & 0x3F {
        0 => (4, *t.get(3)? as usize),
        n => (3, n as usize),
    };
    let data = t.get(head..head + len)?;
    Some((*t.get(1)?, data))
}

pub struct Scripted<I, F> {
    inner: I,
    handler: F,
}

impl<I: Interface, F: FnMut(&[u8]) -> Option<Vec<u8>>> Scripted<I, F> {
    /// `handler` gets every request telegram. `Some(answer)` is returned as
    /// the answer, `None` passes the request on to `inner`.
    pub fn new(inner: I, handler: F) -> Self {
        Self { inner, handler }
    }
}

impl<I: Interface, F: FnMut(&[u8]) -> Option<Vec<u8>>> Interface for Scripted<I, F> {
    fn interface_type(&self) -> &str {
        self.inner.interface_type()
    }
    fn interface_version(&self) -> u32 {
        self.inner.interface_version()
    }
    fn connected(&self) -> bool {
        self.inner.connected()
    }
    fn interface_connect(&mut self) -> IfResult<()> {
        self.inner.interface_connect()
    }
    fn interface_disconnect(&mut self) -> IfResult<()> {
        self.inner.interface_disconnect()
    }
    fn interface_reset(&mut self) -> IfResult<()> {
        self.inner.interface_reset()
    }
    fn interface_boot(&mut self) -> IfResult<()> {
        self.inner.interface_boot()
    }
    fn transmit_data(&mut self, request: &[u8]) -> IfResult<Vec<u8>> {
        match (self.handler)(request) {
            Some(answer) => Ok(answer),
            None => self.inner.transmit_data(request),
        }
    }
    fn transmit_frequent(&mut self, request: &[u8]) -> IfResult<()> {
        self.inner.transmit_frequent(request)
    }
    fn receive_frequent(&mut self) -> IfResult<Vec<u8>> {
        self.inner.receive_frequent()
    }
    fn stop_frequent(&mut self) -> IfResult<()> {
        self.inner.stop_frequent()
    }
    fn raw_data(&mut self, request: &[u8]) -> IfResult<Vec<u8>> {
        self.inner.raw_data(request)
    }
    fn comm_parameter(&self) -> &[u32] {
        self.inner.comm_parameter()
    }
    fn set_comm_parameter(&mut self, pars: Vec<u32>) -> IfResult<()> {
        self.inner.set_comm_parameter(pars)
    }
    fn comm_answer_len(&self) -> &[i16] {
        self.inner.comm_answer_len()
    }
    fn set_comm_answer_len(&mut self, len: Vec<i16>) -> IfResult<()> {
        self.inner.set_comm_answer_len(len)
    }
    fn comm_repeats(&self) -> u32 {
        self.inner.comm_repeats()
    }
    fn set_comm_repeats(&mut self, repeats: u32) {
        self.inner.set_comm_repeats(repeats)
    }
    fn key_bytes(&mut self) -> IfResult<Vec<u8>> {
        self.inner.key_bytes()
    }
    fn state(&mut self) -> IfResult<Vec<u8>> {
        self.inner.state()
    }
    fn loop_test(&mut self) -> IfResult<u32> {
        self.inner.loop_test()
    }
    fn battery_voltage(&mut self) -> IfResult<i64> {
        self.inner.battery_voltage()
    }
    fn ignition_voltage(&mut self) -> IfResult<i64> {
        self.inner.ignition_voltage()
    }
    fn get_port(&mut self, index: u32) -> IfResult<i64> {
        self.inner.get_port(index)
    }
    fn set_port(&mut self, index: u32, value: u32) -> IfResult<()> {
        self.inner.set_port(index, value)
    }
    fn set_program_voltage(&mut self, voltage: u32) -> IfResult<()> {
        self.inner.set_program_voltage(voltage)
    }
    fn switch_si_relais(&mut self, time: u32) -> IfResult<()> {
        self.inner.switch_si_relais(time)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_parts_short_and_long() {
        let t = frame(0x12, TESTER, &[0x21, 0x01]);
        assert_eq!(request_parts(&t), Some((0x12, &[0x21, 0x01][..])));
        let long = frame(0x12, TESTER, &[7; 70]);
        assert_eq!(request_parts(&long), Some((0x12, &[7u8; 70][..])));
        assert_eq!(request_parts(&[0x82, 0x12]), None);
        assert_eq!(request_parts(&[]), None);
    }

    #[test]
    fn answer_has_checksum() {
        let a = answer(0x12, &[0x54, 0xFF, 0x00]);
        assert_eq!(a.len(), 7);
        assert_eq!(a[..6].iter().fold(0u8, |s, b| s.wrapping_add(*b)), a[6]);
    }
}
