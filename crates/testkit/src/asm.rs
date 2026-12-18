//! BEST/2 mini assembler for job bytecode in tests, and a disassembler.
//!
//! Instruction encoding (see `best::vm`): opcode byte, one byte with the two
//! address modes (arg0 in the high nibble), then the operand bytes of arg0 and
//! arg1. The file stores everything XOR 0xF7; the assembler emits plain bytes
//! and `SgbdBuilder` applies the XOR.
//!
//! Opcode numbers come from `best::ops::OPCODES`, so any of the 184 mnemonics
//! can be assembled with [`Asm::op`]. Sugar methods cover what realistic jobs
//! need.
//!
//! ```
//! use testkit::asm::*;
//! let mut a = Asm::new();
//! a.mov(sr(1), Bytes(&[0x82, 0x12, 0xF1, 0x1A, 0x80]))
//!     .xsend(sr(2), sr(1))
//!     .ergs("JOB_STATUS", "OKAY")
//!     .eoj();
//! let code = a.finish();
//! assert_eq!(disassemble(&code.bytes).unwrap().len(), 4);
//! ```

use std::collections::HashMap;

pub use best::operand::{AddrMode, OpData, Operand};
use best::ops::OPCODES;
pub use best::regs::Reg;

use crate::writer::encode;

/// Register shorthands. `ar(n)` is the A register `An` (byte index 16 + n).
pub fn br(n: u8) -> Reg {
    Reg::B(n)
}
pub fn ar(n: u8) -> Reg {
    Reg::B(16 + n)
}
pub fn ir(n: u8) -> Reg {
    Reg::I(n)
}
pub fn lr(n: u8) -> Reg {
    Reg::L(n)
}
pub fn fr(n: u8) -> Reg {
    Reg::F(n)
}
pub fn sr(n: u8) -> Reg {
    Reg::S(n)
}

/// Anything usable as an operand.
pub trait ToOperand {
    fn to_operand(&self) -> Operand;
}

impl ToOperand for Operand {
    fn to_operand(&self) -> Operand {
        self.clone()
    }
}

impl ToOperand for Reg {
    fn to_operand(&self) -> Operand {
        Operand::r(*self)
    }
}

/// A string literal: Windows-1252 bytes plus the terminating NUL, as the
/// BEST/2 compiler stores them.
impl ToOperand for &str {
    fn to_operand(&self) -> Operand {
        let mut b = encode(self);
        b.push(0);
        Operand::imm_str(&b)
    }
}

/// Literal bytes, no terminator.
pub struct Bytes<'a>(pub &'a [u8]);
pub struct Imm8(pub u8);
pub struct Imm16(pub u16);
pub struct Imm32(pub u32);

impl ToOperand for Bytes<'_> {
    fn to_operand(&self) -> Operand {
        Operand::imm_str(self.0)
    }
}
impl ToOperand for Imm8 {
    fn to_operand(&self) -> Operand {
        Operand::imm8(self.0)
    }
}
impl ToOperand for Imm16 {
    fn to_operand(&self) -> Operand {
        Operand::imm16(self.0)
    }
}
impl ToOperand for Imm32 {
    fn to_operand(&self) -> Operand {
        Operand::imm32(self.0)
    }
}

/// No operand.
pub struct Nothing;
impl ToOperand for Nothing {
    fn to_operand(&self) -> Operand {
        Operand::none()
    }
}

fn val(v: u32) -> OpData {
    OpData::Val(v)
}
fn rg(r: Reg) -> OpData {
    OpData::Reg(r)
}

/// `S[idx]` with an immediate index (mode IdxImm).
pub fn idx(s: Reg, index: u16) -> Operand {
    Operand::new(AddrMode::IdxImm, rg(s), val(index as u32), OpData::None)
}
/// `S[reg]` (mode IdxReg).
pub fn idx_reg(s: Reg, index: Reg) -> Operand {
    Operand::new(AddrMode::IdxReg, rg(s), rg(index), OpData::None)
}
/// `S[reg + imm]` (mode IdxRegImm).
pub fn idx_reg_imm(s: Reg, index: Reg, add: u16) -> Operand {
    Operand::new(AddrMode::IdxRegImm, rg(s), rg(index), val(add as u32))
}
/// `S[idx : len]`, both immediate (mode IdxImmLenImm).
pub fn slice(s: Reg, index: u16, len: u16) -> Operand {
    Operand::new(
        AddrMode::IdxImmLenImm,
        rg(s),
        val(index as u32),
        val(len as u32),
    )
}
/// `S[idx : lenreg]` (mode IdxImmLenReg).
pub fn slice_len_reg(s: Reg, index: u16, len: Reg) -> Operand {
    Operand::new(AddrMode::IdxImmLenReg, rg(s), val(index as u32), rg(len))
}
/// `S[idxreg : len]` (mode IdxRegLenImm).
pub fn slice_idx_reg(s: Reg, index: Reg, len: u16) -> Operand {
    Operand::new(AddrMode::IdxRegLenImm, rg(s), rg(index), val(len as u32))
}
/// `S[idxreg : lenreg]` (mode IdxRegLenReg).
pub fn slice_regs(s: Reg, index: Reg, len: Reg) -> Operand {
    Operand::new(AddrMode::IdxRegLenReg, rg(s), rg(index), rg(len))
}

/// Opcode number of a mnemonic, e.g. `"xsend"` is 0x2A. Panics if unknown.
pub fn opcode(name: &str) -> u8 {
    OPCODES
        .iter()
        .find(|o| o.name == name)
        .unwrap_or_else(|| panic!("unknown BEST/2 mnemonic {name:?}"))
        .code
}

/// The byte `Reg::from_code` maps back to `r`. Panics for registers without a code.
pub fn reg_code(r: Reg) -> u8 {
    match r {
        Reg::B(n) if n < 16 => n,
        Reg::B(n) if n < 32 => 0x80 + (n - 16),
        Reg::I(n) if n < 8 => 0x10 + n,
        Reg::I(n) if n < 16 => 0x90 + (n - 8),
        Reg::L(n) if n < 4 => 0x18 + n,
        Reg::L(n) if n < 8 => 0x98 + (n - 4),
        Reg::S(n) if n < 8 => 0x1C + n,
        Reg::S(n) if n < 16 => 0x2C + (n - 8),
        Reg::F(n) if n < 8 => 0x24 + n,
        other => panic!("register {other:?} has no code"),
    }
}

fn reg_of(d: &OpData) -> u8 {
    match d {
        OpData::Reg(r) => reg_code(*r),
        other => panic!("operand data {other:?} is not a register"),
    }
}

fn val_of(d: &OpData) -> u32 {
    match d {
        OpData::Val(v) => *v,
        other => panic!("operand data {other:?} is not a value"),
    }
}

fn u16_of(d: &OpData) -> [u8; 2] {
    let v = val_of(d);
    assert!(v <= 0xFFFF, "index {v} does not fit 16 bits");
    (v as u16).to_le_bytes()
}

/// Bytes of one operand, the inverse of the operand fetch in `best::vm`.
pub fn encode_operand(op: &Operand) -> Vec<u8> {
    use AddrMode::*;
    match op.mode {
        None => vec![],
        RegS | RegAb | RegI | RegL => vec![reg_of(&op.d1)],
        Imm8 => vec![val_of(&op.d1) as u8],
        Imm16 => u16_of(&op.d1).to_vec(),
        Imm32 => val_of(&op.d1).to_le_bytes().to_vec(),
        ImmStr => match &op.d1 {
            OpData::Bytes(b) => {
                let len = i16::try_from(b.len()).expect("string longer than 32767 bytes");
                let mut v = len.to_le_bytes().to_vec();
                v.extend(b);
                v
            }
            other => panic!("ImmStr data {other:?}"),
        },
        IdxImm => [vec![reg_of(&op.d1)], u16_of(&op.d2).to_vec()].concat(),
        IdxReg => vec![reg_of(&op.d1), reg_of(&op.d2)],
        IdxRegImm => [
            vec![reg_of(&op.d1), reg_of(&op.d2)],
            u16_of(&op.d3).to_vec(),
        ]
        .concat(),
        IdxImmLenImm => [
            vec![reg_of(&op.d1)],
            u16_of(&op.d2).to_vec(),
            u16_of(&op.d3).to_vec(),
        ]
        .concat(),
        IdxImmLenReg => [
            vec![reg_of(&op.d1)],
            u16_of(&op.d2).to_vec(),
            vec![reg_of(&op.d3)],
        ]
        .concat(),
        IdxRegLenImm => [
            vec![reg_of(&op.d1), reg_of(&op.d2)],
            u16_of(&op.d3).to_vec(),
        ]
        .concat(),
        IdxRegLenReg => vec![reg_of(&op.d1), reg_of(&op.d2), reg_of(&op.d3)],
    }
}

/// Bytes of one instruction (plain, not XORed).
pub fn encode_instr(opcode: u8, a0: &Operand, a1: &Operand) -> Vec<u8> {
    let mut v = vec![opcode, (a0.mode as u8) << 4 | a1.mode as u8];
    v.extend(encode_operand(a0));
    v.extend(encode_operand(a1));
    v
}

/// One decoded instruction. A near jump keeps its relative displacement in
/// `a0` (the VM adds the address of the next instruction).
#[derive(Debug, Clone, PartialEq)]
pub struct Instr {
    /// Offset from the start of the code.
    pub offset: usize,
    pub opcode: u8,
    pub a0: Operand,
    pub a1: Operand,
    /// Encoded length.
    pub len: usize,
}

impl Instr {
    pub fn name(&self) -> &'static str {
        OPCODES[self.opcode as usize].name
    }

    /// Absolute code offset a near jump goes to.
    pub fn jump_target(&self) -> Option<usize> {
        let oc = &OPCODES[self.opcode as usize];
        match (oc.arg0_is_near_address, self.a0.mode, &self.a0.d1) {
            (true, AddrMode::Imm32, OpData::Val(rel)) => {
                Some((self.offset + self.len).wrapping_add(*rel as i32 as isize as usize))
            }
            _ => None,
        }
    }
}

/// Decodes plain bytecode. Independent of the VM's decoder (which the tests
/// compare against through the VM trace).
pub fn disassemble(code: &[u8]) -> Result<Vec<Instr>, String> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < code.len() {
        let start = pos;
        let take = |pos: &mut usize, n: usize| -> Result<Vec<u8>, String> {
            let b = code
                .get(*pos..*pos + n)
                .ok_or_else(|| format!("truncated at {:#x}", *pos))?;
            *pos += n;
            Ok(b.to_vec())
        };
        let head = take(&mut pos, 2)?;
        if head[0] as usize >= OPCODES.len() {
            return Err(format!(
                "opcode {:#04x} out of range at {start:#x}",
                head[0]
            ));
        }
        let a0 = decode_operand(code, &mut pos, AddrMode::from_nibble(head[1] >> 4))?;
        let a1 = decode_operand(code, &mut pos, AddrMode::from_nibble(head[1]))?;
        out.push(Instr {
            offset: start,
            opcode: head[0],
            a0,
            a1,
            len: pos - start,
        });
    }
    Ok(out)
}

fn decode_operand(code: &[u8], pos: &mut usize, mode: AddrMode) -> Result<Operand, String> {
    use AddrMode::*;
    let size = match mode {
        None => 0,
        RegS | RegAb | RegI | RegL | Imm8 => 1,
        Imm16 | IdxReg | ImmStr => 2,
        IdxImm | IdxRegLenReg => 3,
        Imm32 | IdxRegImm | IdxImmLenReg | IdxRegLenImm => 4,
        IdxImmLenImm => 5,
    };
    let b = code
        .get(*pos..*pos + size)
        .ok_or_else(|| format!("truncated operand at {:#x}", *pos))?
        .to_vec();
    *pos += size;
    let reg = |x: u8| -> Result<OpData, String> {
        Reg::from_code(x)
            .map(OpData::Reg)
            .map_err(|e| e.to_string())
    };
    let u16_at = |o: usize| OpData::Val(u16::from_le_bytes([b[o], b[o + 1]]) as u32);
    let (d1, d2, d3) = match mode {
        None => (OpData::None, OpData::None, OpData::None),
        RegS | RegAb | RegI | RegL => (reg(b[0])?, OpData::None, OpData::None),
        Imm8 => (OpData::Val(b[0] as u32), OpData::None, OpData::None),
        Imm16 => (u16_at(0), OpData::None, OpData::None),
        Imm32 => (
            OpData::Val(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            OpData::None,
            OpData::None,
        ),
        ImmStr => {
            let len = i16::from_le_bytes([b[0], b[1]]).max(0) as usize;
            let s = code
                .get(*pos..*pos + len)
                .ok_or_else(|| format!("truncated string at {:#x}", *pos))?
                .to_vec();
            *pos += len;
            (OpData::Bytes(s), OpData::None, OpData::None)
        }
        IdxImm => (reg(b[0])?, u16_at(1), OpData::None),
        IdxReg => (reg(b[0])?, reg(b[1])?, OpData::None),
        IdxRegImm => (reg(b[0])?, reg(b[1])?, u16_at(2)),
        IdxImmLenImm => (reg(b[0])?, u16_at(1), u16_at(3)),
        IdxImmLenReg => (reg(b[0])?, u16_at(1), reg(b[3])?),
        IdxRegLenImm => (reg(b[0])?, reg(b[1])?, u16_at(2)),
        IdxRegLenReg => (reg(b[0])?, reg(b[1])?, reg(b[2])?),
    };
    Ok(Operand::new(mode, d1, d2, d3))
}

/// Assembled job code.
#[derive(Debug, Clone)]
pub struct Code {
    pub bytes: Vec<u8>,
    /// What was assembled, in order, with jump displacements resolved.
    pub listing: Vec<Instr>,
    pub labels: HashMap<String, usize>,
}

impl AsRef<[u8]> for Code {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

struct Fixup {
    instr: usize,
    label: String,
}

/// The assembler. Methods return `&mut Self` so calls chain.
#[derive(Default)]
pub struct Asm {
    bytes: Vec<u8>,
    listing: Vec<Instr>,
    labels: HashMap<String, usize>,
    fixups: Vec<Fixup>,
}

impl Asm {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current offset from the start of the code.
    pub fn here(&self) -> usize {
        self.bytes.len()
    }

    /// Any opcode by mnemonic.
    pub fn op(&mut self, mnemonic: &str, a0: impl ToOperand, a1: impl ToOperand) -> &mut Self {
        self.emit(opcode(mnemonic), a0.to_operand(), a1.to_operand())
    }

    pub fn op0(&mut self, mnemonic: &str) -> &mut Self {
        self.op(mnemonic, Nothing, Nothing)
    }

    pub fn op1(&mut self, mnemonic: &str, a0: impl ToOperand) -> &mut Self {
        self.op(mnemonic, a0, Nothing)
    }

    fn emit(&mut self, opcode: u8, a0: Operand, a1: Operand) -> &mut Self {
        let b = encode_instr(opcode, &a0, &a1);
        self.listing.push(Instr {
            offset: self.bytes.len(),
            opcode,
            a0,
            a1,
            len: b.len(),
        });
        self.bytes.extend(b);
        self
    }

    /// Defines a label at the current offset.
    pub fn label(&mut self, name: &str) -> &mut Self {
        let prev = self.labels.insert(name.into(), self.bytes.len());
        assert!(prev.is_none(), "label {name} defined twice");
        self
    }

    /// Near jump: any of jump/jz/jnz/jc/jae/jg/... to a label (Imm32 relative).
    pub fn jmp(&mut self, mnemonic: &str, label: &str) -> &mut Self {
        self.jmp_with(mnemonic, label, Nothing)
    }

    /// Near jump with an arg1, e.g. `jt` with a trap bit, or `etag` with a name.
    pub fn jmp_with(&mut self, mnemonic: &str, label: &str, a1: impl ToOperand) -> &mut Self {
        let code = opcode(mnemonic);
        assert!(
            OPCODES[code as usize].arg0_is_near_address,
            "{mnemonic} is no near jump"
        );
        self.fixups.push(Fixup {
            instr: self.listing.len(),
            label: label.into(),
        });
        self.emit(code, Operand::imm32(0), a1.to_operand())
    }

    pub fn jump(&mut self, label: &str) -> &mut Self {
        self.jmp("jump", label)
    }
    pub fn jz(&mut self, label: &str) -> &mut Self {
        self.jmp("jz", label)
    }
    pub fn jnz(&mut self, label: &str) -> &mut Self {
        self.jmp("jnz", label)
    }
    /// Jump if an error was trapped.
    pub fn jt(&mut self, label: &str) -> &mut Self {
        self.jmp("jt", label)
    }
    /// Jump if no error was trapped.
    pub fn jnt(&mut self, label: &str) -> &mut Self {
        self.jmp("jnt", label)
    }

    // --- data movement and arithmetic ---
    pub fn mov(&mut self, dst: impl ToOperand, src: impl ToOperand) -> &mut Self {
        self.op("move", dst, src)
    }
    pub fn clear(&mut self, r: impl ToOperand) -> &mut Self {
        self.op1("clear", r)
    }
    pub fn comp(&mut self, a: impl ToOperand, b: impl ToOperand) -> &mut Self {
        self.op("comp", a, b)
    }
    pub fn adds(&mut self, a: impl ToOperand, b: impl ToOperand) -> &mut Self {
        self.op("adds", a, b)
    }
    pub fn subb(&mut self, a: impl ToOperand, b: impl ToOperand) -> &mut Self {
        self.op("subb", a, b)
    }
    pub fn mult(&mut self, a: impl ToOperand, b: impl ToOperand) -> &mut Self {
        self.op("mult", a, b)
    }
    pub fn divs(&mut self, a: impl ToOperand, b: impl ToOperand) -> &mut Self {
        self.op("divs", a, b)
    }
    pub fn and(&mut self, a: impl ToOperand, b: impl ToOperand) -> &mut Self {
        self.op("and", a, b)
    }
    pub fn or(&mut self, a: impl ToOperand, b: impl ToOperand) -> &mut Self {
        self.op("or", a, b)
    }
    pub fn xor(&mut self, a: impl ToOperand, b: impl ToOperand) -> &mut Self {
        self.op("xor", a, b)
    }

    // --- strings ---
    pub fn scat(&mut self, dst: impl ToOperand, src: impl ToOperand) -> &mut Self {
        self.op("scat", dst, src)
    }
    pub fn strcat(&mut self, dst: impl ToOperand, src: impl ToOperand) -> &mut Self {
        self.op("strcat", dst, src)
    }
    pub fn slen(&mut self, dst: impl ToOperand, src: impl ToOperand) -> &mut Self {
        self.op("slen", dst, src)
    }
    pub fn strlen(&mut self, dst: impl ToOperand, src: impl ToOperand) -> &mut Self {
        self.op("strlen", dst, src)
    }
    pub fn strcmp(&mut self, a: impl ToOperand, b: impl ToOperand) -> &mut Self {
        self.op("strcmp", a, b)
    }
    pub fn fix2hex(&mut self, dst: impl ToOperand, src: impl ToOperand) -> &mut Self {
        self.op("fix2hex", dst, src)
    }
    pub fn fix2dez(&mut self, dst: impl ToOperand, src: impl ToOperand) -> &mut Self {
        self.op("fix2dez", dst, src)
    }
    pub fn fix2flt(&mut self, dst: impl ToOperand, src: impl ToOperand) -> &mut Self {
        self.op("fix2flt", dst, src)
    }
    pub fn a2flt(&mut self, dst: impl ToOperand, src: impl ToOperand) -> &mut Self {
        self.op("a2flt", dst, src)
    }
    pub fn fmul(&mut self, a: impl ToOperand, b: impl ToOperand) -> &mut Self {
        self.op("fmul", a, b)
    }

    // --- job end and results ---
    pub fn eoj(&mut self) -> &mut Self {
        self.op0("eoj")
    }
    /// `eoj` with a job status text (system result JOBSTATUS).
    pub fn eoj_status(&mut self, status: &str) -> &mut Self {
        self.op1("eoj", status)
    }
    pub fn enewset(&mut self) -> &mut Self {
        self.op0("enewset")
    }
    pub fn ergb(&mut self, name: &str, v: impl ToOperand) -> &mut Self {
        self.op("ergb", name, v)
    }
    pub fn ergw(&mut self, name: &str, v: impl ToOperand) -> &mut Self {
        self.op("ergw", name, v)
    }
    pub fn ergd(&mut self, name: &str, v: impl ToOperand) -> &mut Self {
        self.op("ergd", name, v)
    }
    pub fn ergc(&mut self, name: &str, v: impl ToOperand) -> &mut Self {
        self.op("ergc", name, v)
    }
    pub fn ergi(&mut self, name: &str, v: impl ToOperand) -> &mut Self {
        self.op("ergi", name, v)
    }
    pub fn ergl(&mut self, name: &str, v: impl ToOperand) -> &mut Self {
        self.op("ergl", name, v)
    }
    pub fn ergr(&mut self, name: &str, v: impl ToOperand) -> &mut Self {
        self.op("ergr", name, v)
    }
    /// String result; `v` is a register, indexed operand or a literal.
    pub fn ergs(&mut self, name: &str, v: impl ToOperand) -> &mut Self {
        self.op("ergs", name, v)
    }
    pub fn ergy(&mut self, name: &str, v: impl ToOperand) -> &mut Self {
        self.op("ergy", name, v)
    }
    /// System result (`ergsysi`), e.g. `!INITIALISIERUNG`.
    pub fn ergsysi(&mut self, name: &str, v: impl ToOperand) -> &mut Self {
        self.op("ergsysi", name, v)
    }

    // --- errors ---
    pub fn settmr(&mut self, mask: u32) -> &mut Self {
        self.op1("settmr", Imm32(mask))
    }
    pub fn sett(&mut self, bit: u32) -> &mut Self {
        self.op1("sett", Imm32(bit))
    }
    pub fn clrt(&mut self) -> &mut Self {
        self.op0("clrt")
    }
    pub fn eerr(&mut self) -> &mut Self {
        self.op0("eerr")
    }
    pub fn generr(&mut self, code: u32) -> &mut Self {
        self.op1("generr", Imm32(code))
    }

    // --- interface ---
    pub fn xconnect(&mut self) -> &mut Self {
        self.op0("xconnect")
    }
    pub fn xhangup(&mut self) -> &mut Self {
        self.op0("xhangup")
    }
    /// Comm parameters; `pars` as built by [`comm_params_u32`].
    pub fn xsetpar(&mut self, pars: &[u8]) -> &mut Self {
        self.op1("xsetpar", Bytes(pars))
    }
    pub fn xawlen(&mut self, lens: &[i16]) -> &mut Self {
        let b: Vec<u8> = lens.iter().flat_map(|l| l.to_le_bytes()).collect();
        self.op1("xawlen", Bytes(&b))
    }
    pub fn xsend(&mut self, response: impl ToOperand, request: impl ToOperand) -> &mut Self {
        self.op("xsend", response, request)
    }
    pub fn xsendf(&mut self, request: impl ToOperand) -> &mut Self {
        self.op1("xsendf", request)
    }
    pub fn xrequf(&mut self, response: impl ToOperand) -> &mut Self {
        self.op1("xrequf", response)
    }
    pub fn xstopf(&mut self) -> &mut Self {
        self.op0("xstopf")
    }
    pub fn xreps(&mut self, n: u8) -> &mut Self {
        self.op1("xreps", Imm8(n))
    }

    // --- tables ---
    pub fn tabset(&mut self, table: &str) -> &mut Self {
        self.op1("tabset", table)
    }
    /// Table from another file (`base` is a file name without extension).
    pub fn tabsetex(&mut self, table: &str, base: &str) -> &mut Self {
        self.op("tabsetex", table, base)
    }
    /// Seek a string in a column; the zero flag is set when not found.
    pub fn tabseek(&mut self, column: &str, value: impl ToOperand) -> &mut Self {
        self.op("tabseek", column, value)
    }
    /// Seek a number in a column.
    pub fn tabseeku(&mut self, column: &str, value: impl ToOperand) -> &mut Self {
        self.op("tabseeku", column, value)
    }
    pub fn tabget(&mut self, dst: impl ToOperand, column: &str) -> &mut Self {
        self.op("tabget", dst, column)
    }
    pub fn tabline(&mut self, row: impl ToOperand) -> &mut Self {
        self.op1("tabline", row)
    }
    pub fn tabrows(&mut self, dst: impl ToOperand) -> &mut Self {
        self.op1("tabrows", dst)
    }
    pub fn tabcols(&mut self, dst: impl ToOperand) -> &mut Self {
        self.op1("tabcols", dst)
    }

    // --- arguments ---
    /// Integer argument number `n` (1 based) into a register.
    pub fn parl(&mut self, dst: impl ToOperand, n: u8) -> &mut Self {
        self.op("parl", dst, Imm8(n))
    }
    /// String argument number `n` (1 based).
    pub fn pars(&mut self, dst: impl ToOperand, n: u8) -> &mut Self {
        self.op("pars", dst, Imm8(n))
    }
    /// Number of arguments.
    pub fn parn(&mut self, dst: impl ToOperand) -> &mut Self {
        self.op1("parn", dst)
    }
    /// Whole binary argument.
    pub fn pary(&mut self, dst: impl ToOperand) -> &mut Self {
        self.op1("pary", dst)
    }

    /// Resolves the jump labels and returns the code.
    pub fn finish(mut self) -> Code {
        for fx in std::mem::take(&mut self.fixups) {
            let target = *self
                .labels
                .get(&fx.label)
                .unwrap_or_else(|| panic!("undefined label {}", fx.label));
            let ins = &mut self.listing[fx.instr];
            let rel = (target as i64 - (ins.offset + ins.len) as i64) as i32 as u32;
            ins.a0 = Operand::imm32(rel);
            // arg0 is Imm32 and comes first, right after the two head bytes.
            self.bytes[ins.offset + 2..ins.offset + 6].copy_from_slice(&rel.to_le_bytes());
        }
        Code {
            bytes: self.bytes,
            listing: self.listing,
            labels: self.labels,
        }
    }
}

/// Comm parameter bytes for `xsetpar` with 32-bit elements. The concept in the
/// first element must have 0x01 in its second byte (e.g. 0x010F).
pub fn comm_params_u32(pars: &[u32]) -> Vec<u8> {
    assert_eq!(
        (pars[0] >> 8) & 0xFF,
        0x01,
        "32-bit parameter lists need a concept like 0x01xx"
    );
    pars.iter().flat_map(|p| p.to_le_bytes()).collect()
}

/// Comm parameter bytes with 16-bit elements (DS2 concepts 0x0001, 0x0005, 0x0006).
pub fn comm_params_u16(pars: &[u16]) -> Vec<u8> {
    assert_eq!(
        pars[0] >> 8,
        0x00,
        "16-bit parameter lists need a concept below 0x100"
    );
    pars.iter().flat_map(|p| p.to_le_bytes()).collect()
}
