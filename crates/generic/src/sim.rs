//! Simulated K-line for tests: a [`SerialLink`] with simulated time, the
//! echo of a K+DCAN cable and scripted ECUs. Made up from the ISO 14230
//! telegram format, no car and no BMW data.
//!
//! An ECU is a handler: it gets the request (service id first) and returns
//! the answers, each one a data payload that the bus wraps into a telegram
//! (format byte, tester, ECU address, checksum). No answer, no telegram.
//! The ECU does not track sessions, scripts that need it keep their own state.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use best::telegram::{calc_checksum_bmw_fast, tel_length_bmw_fast};
use obd::link::{Parity, SerialLink};

use crate::kline::{OBD2_FUNCTIONAL, TESTER};

/// What an ECU is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub functional: bool,
    pub target: u8,
    /// Service id first.
    pub data: Vec<u8>,
}

/// Answers (data payloads) to a request. Empty: stays silent.
pub type Handler = Box<dyn FnMut(&Request) -> Vec<Vec<u8>> + Send>;

struct Ecu {
    address: u8,
    /// Listens to the functional OBD-II address 0x33.
    obd2: bool,
    handler: Handler,
}

struct State {
    now: u64,
    echo: bool,
    rx: VecDeque<(u64, u8)>,
    pending: Vec<u8>,
    ecus: Vec<Ecu>,
    /// Telegrams the tester sent, without checksum.
    wire: Vec<Vec<u8>>,
    breaks: usize,
    /// Delay of an answer after the request (µs).
    answer_delay_us: u64,
}

#[derive(Clone)]
pub struct SimBus(Arc<Mutex<State>>);

impl Default for SimBus {
    fn default() -> Self {
        SimBus::new()
    }
}

impl SimBus {
    pub fn new() -> SimBus {
        SimBus(Arc::new(Mutex::new(State {
            now: 1_000_000,
            echo: true,
            rx: VecDeque::new(),
            pending: Vec::new(),
            ecus: Vec::new(),
            wire: Vec::new(),
            breaks: 0,
            answer_delay_us: 30_000,
        })))
    }

    fn st(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    /// Adds an ECU with a handler.
    pub fn add_ecu(
        &self,
        address: u8,
        obd2: bool,
        handler: impl FnMut(&Request) -> Vec<Vec<u8>> + Send + 'static,
    ) {
        self.st().ecus.push(Ecu {
            address,
            obd2,
            handler: Box::new(handler),
        });
    }

    /// Adds an ECU that answers from a list: the first entry whose request
    /// is a prefix of the received data gives the answers.
    pub fn add_script(&self, address: u8, obd2: bool, script: Vec<(Vec<u8>, Vec<Vec<u8>>)>) {
        self.add_ecu(address, obd2, move |req| {
            script
                .iter()
                .find(|(prefix, _)| req.data.starts_with(prefix))
                .map(|(_, answers)| answers.clone())
                .unwrap_or_default()
        });
    }

    /// Turns the echo of the cable off (a cable that does not echo).
    pub fn set_echo(&self, on: bool) {
        self.st().echo = on;
    }

    /// Telegrams that went on the wire, without checksum.
    pub fn wire(&self) -> Vec<Vec<u8>> {
        self.st().wire.clone()
    }

    /// Data payloads of the telegrams on the wire.
    pub fn sent_data(&self) -> Vec<Vec<u8>> {
        self.st()
            .wire
            .iter()
            .filter_map(|t| crate::kline::parse_telegram(t).ok().map(|t| t.data))
            .collect()
    }

    /// Wake up pulses seen.
    pub fn wakes(&self) -> usize {
        self.st().breaks
    }

    /// Simulated time (µs).
    pub fn now_us(&self) -> u64 {
        self.st().now
    }

    pub fn link(&self) -> Box<dyn SerialLink> {
        Box::new(self.clone())
    }
}

fn frame(source: u8, ecu: u8, data: &[u8]) -> Vec<u8> {
    let mut t = if data.len() < 0x40 {
        vec![0x80 | data.len() as u8, source, ecu]
    } else {
        vec![0x80, source, ecu, data.len() as u8]
    };
    t.extend_from_slice(data);
    let cs = calc_checksum_bmw_fast(&t, t.len());
    t.push(cs);
    t
}

impl State {
    fn available(&self) -> usize {
        self.rx.iter().take_while(|(t, _)| *t <= self.now).count()
    }

    fn handle_telegram(&mut self, tel: &[u8]) {
        let Ok(parsed) = crate::kline::parse_telegram(tel) else {
            return;
        };
        let request = Request {
            functional: tel[0] & 0xC0 == 0xC0,
            target: parsed.target,
            data: parsed.data,
        };
        let mut t = self.now + self.answer_delay_us;
        let mut out = Vec::new();
        for ecu in &mut self.ecus {
            let hit = if request.target == OBD2_FUNCTIONAL {
                ecu.obd2
            } else {
                ecu.address == request.target
            };
            if !hit {
                continue;
            }
            for answer in (ecu.handler)(&request) {
                out.push((t, frame(TESTER, ecu.address, &answer)));
                t += 10_000;
            }
            t += 5_000;
        }
        for (at, bytes) in out {
            for b in bytes {
                self.rx.push_back((at, b));
            }
        }
        self.rx.make_contiguous().sort_by_key(|(t, _)| *t);
    }
}

impl SerialLink for SimBus {
    fn set_config(&mut self, _baud_rate: u32, _data_bits: u8, _parity: Parity) -> io::Result<()> {
        Ok(())
    }

    fn set_dtr(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }

    fn set_rts(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }

    fn dsr(&mut self) -> io::Result<bool> {
        Ok(true)
    }

    fn set_break(&mut self, on: bool) -> io::Result<()> {
        if on {
            self.st().breaks += 1;
        }
        Ok(())
    }

    fn purge_input(&mut self) -> io::Result<()> {
        let mut st = self.st();
        let now = st.now;
        st.rx.retain(|(t, _)| *t > now);
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let mut st = self.st();
        let now = st.now;
        if st.echo {
            for b in data {
                st.rx.push_back((now, *b));
            }
        }
        st.pending.extend_from_slice(data);
        while let Some(total) = tel_length_bmw_fast(&st.pending).map(|l| l + 1) {
            if st.pending.len() < total {
                break;
            }
            let tel: Vec<u8> = st.pending.drain(..total).collect();
            let (body, cs) = tel.split_at(total - 1);
            if calc_checksum_bmw_fast(body, body.len()) != cs[0] {
                continue;
            }
            st.wire.push(body.to_vec());
            st.handle_telegram(body);
        }
        Ok(())
    }

    fn bytes_to_read(&mut self) -> io::Result<usize> {
        Ok(self.st().available())
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut st = self.st();
        let n = st.available().min(buf.len());
        for b in buf.iter_mut().take(n) {
            *b = st.rx.pop_front().unwrap().1;
        }
        Ok(n)
    }

    fn wait_rx(&mut self, ms: u64) {
        self.st().now += ms * 1000;
    }

    fn now_us(&self) -> u64 {
        self.st().now
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.st().now += ms * 1000;
    }

    fn spin_until(&mut self, t_us: u64) {
        let mut st = self.st();
        if st.now < t_us {
            st.now = t_us;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_and_answer_arrive_in_order() {
        let bus = SimBus::new();
        bus.add_script(0x12, false, vec![(vec![0x3E], vec![vec![0x7E]])]);
        let mut link = bus.link();
        let t0 = link.now_us();
        link.write(&[0x81, 0x12, 0xF1, 0x3E, 0xC2]).unwrap();
        // The echo is there at once, the answer after the answer delay.
        assert_eq!(link.bytes_to_read().unwrap(), 5);
        let mut buf = [0u8; 16];
        assert_eq!(link.read(&mut buf).unwrap(), 5);
        assert_eq!(link.bytes_to_read().unwrap(), 0);
        link.sleep_ms(31);
        assert_eq!(link.bytes_to_read().unwrap(), 5);
        let n = link.read(&mut buf).unwrap();
        assert_eq!(&buf[..4], &[0x81, 0xF1, 0x12, 0x7E]);
        assert_eq!(n, 5);
        assert!(link.now_us() > t0);
        assert_eq!(bus.wire(), vec![vec![0x81, 0x12, 0xF1, 0x3E]]);
    }

    #[test]
    fn wrong_checksum_is_ignored_and_functional_goes_to_obd_ecus_only() {
        let bus = SimBus::new();
        bus.add_script(
            0x11,
            true,
            vec![(vec![0x03], vec![vec![0x43, 0, 0, 0, 0, 0, 0]])],
        );
        bus.add_script(0x12, false, vec![(vec![0x03], vec![vec![0x43]])]);
        let mut link = bus.link();
        link.write(&[0xC1, 0x33, 0xF1, 0x03, 0x00]).unwrap();
        assert!(bus.wire().is_empty());
        link.write(&[0xC1, 0x33, 0xF1, 0x03, 0xE8]).unwrap();
        assert_eq!(bus.wire().len(), 1);
        link.sleep_ms(100);
        let mut buf = [0u8; 64];
        let n = link.read(&mut buf).unwrap();
        // Echo of both writes (10 bytes) and one answer of the OBD ECU (11 bytes).
        assert_eq!(n, 10 + 11);
        assert_eq!(buf[10 + 2], 0x11);
    }

    #[test]
    fn long_answers_get_a_length_byte_and_breaks_are_counted() {
        let t = frame(0xF1, 0x12, &[0x5A; 70]);
        assert_eq!(&t[..4], &[0x80, 0xF1, 0x12, 70]);
        let bus = SimBus::new();
        let mut link = bus.link();
        link.set_break(true).unwrap();
        link.set_break(false).unwrap();
        link.set_config(10400, 8, Parity::None).unwrap();
        link.set_dtr(false).unwrap();
        link.set_rts(false).unwrap();
        assert!(link.dsr().unwrap());
        link.spin_until(2_000_000);
        link.purge_input().unwrap();
        assert_eq!(bus.wakes(), 1);
        assert_eq!(bus.now_us(), 2_000_000);
    }
}
