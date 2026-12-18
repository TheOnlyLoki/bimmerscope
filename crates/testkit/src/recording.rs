//! An `Interface` wrapper that logs what the jobs do, so tests can check what
//! reached the interface (or, below the diag gate, what did not).

use std::sync::{Arc, Mutex};

use best::Interface;
use best::iface::IfResult;

#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    Connect,
    Disconnect,
    Reset,
    Boot,
    Transmit(Vec<u8>),
    TransmitFrequent(Vec<u8>),
    ReceiveFrequent,
    StopFrequent,
    Raw(Vec<u8>),
    SetCommParameter(Vec<u32>),
    SetCommAnswerLen(Vec<i16>),
    SetCommRepeats(u32),
}

/// Shared handle to the log; clone it before the interface moves away.
#[derive(Debug, Clone, Default)]
pub struct CallLog(Arc<Mutex<Vec<Call>>>);

impl CallLog {
    pub fn new() -> Self {
        Self::default()
    }

    fn push(&self, c: Call) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(c);
    }

    pub fn calls(&self) -> Vec<Call> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Requests passed to `transmit_data`, in order.
    pub fn transmits(&self) -> Vec<Vec<u8>> {
        self.calls()
            .into_iter()
            .filter_map(|c| match c {
                Call::Transmit(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    pub fn count(&self, f: impl Fn(&Call) -> bool) -> usize {
        self.calls().iter().filter(|c| f(c)).count()
    }
}

pub struct Recording<I> {
    inner: I,
    log: CallLog,
}

impl<I: Interface> Recording<I> {
    pub fn new(inner: I, log: CallLog) -> Self {
        Self { inner, log }
    }
}

impl<I: Interface> Interface for Recording<I> {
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
        self.log.push(Call::Connect);
        self.inner.interface_connect()
    }
    fn interface_disconnect(&mut self) -> IfResult<()> {
        self.log.push(Call::Disconnect);
        self.inner.interface_disconnect()
    }
    fn interface_reset(&mut self) -> IfResult<()> {
        self.log.push(Call::Reset);
        self.inner.interface_reset()
    }
    fn interface_boot(&mut self) -> IfResult<()> {
        self.log.push(Call::Boot);
        self.inner.interface_boot()
    }
    fn transmit_data(&mut self, request: &[u8]) -> IfResult<Vec<u8>> {
        self.log.push(Call::Transmit(request.to_vec()));
        self.inner.transmit_data(request)
    }
    fn transmit_frequent(&mut self, request: &[u8]) -> IfResult<()> {
        self.log.push(Call::TransmitFrequent(request.to_vec()));
        self.inner.transmit_frequent(request)
    }
    fn receive_frequent(&mut self) -> IfResult<Vec<u8>> {
        self.log.push(Call::ReceiveFrequent);
        self.inner.receive_frequent()
    }
    fn stop_frequent(&mut self) -> IfResult<()> {
        self.log.push(Call::StopFrequent);
        self.inner.stop_frequent()
    }
    fn raw_data(&mut self, request: &[u8]) -> IfResult<Vec<u8>> {
        self.log.push(Call::Raw(request.to_vec()));
        self.inner.raw_data(request)
    }
    fn comm_parameter(&self) -> &[u32] {
        self.inner.comm_parameter()
    }
    fn set_comm_parameter(&mut self, pars: Vec<u32>) -> IfResult<()> {
        self.log.push(Call::SetCommParameter(pars.clone()));
        self.inner.set_comm_parameter(pars)
    }
    fn comm_answer_len(&self) -> &[i16] {
        self.inner.comm_answer_len()
    }
    fn set_comm_answer_len(&mut self, len: Vec<i16>) -> IfResult<()> {
        self.log.push(Call::SetCommAnswerLen(len.clone()));
        self.inner.set_comm_answer_len(len)
    }
    fn comm_repeats(&self) -> u32 {
        self.inner.comm_repeats()
    }
    fn set_comm_repeats(&mut self, repeats: u32) {
        self.log.push(Call::SetCommRepeats(repeats));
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
