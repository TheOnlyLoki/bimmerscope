//! The assembler against its own disassembler. The VM's decoder is compared in
//! `crates/best/tests/synthetic_vm.rs`.

use best::ops::OPCODES;
use best::regs::Reg;
use testkit::asm::*;

fn all_regs() -> Vec<Reg> {
    let mut v = Vec::new();
    v.extend((0..32).map(Reg::B));
    v.extend((0..16).map(Reg::I));
    v.extend((0..8).map(Reg::L));
    v.extend((0..16).map(Reg::S));
    v.extend((0..8).map(Reg::F));
    v
}

/// One operand of every address mode.
pub fn samples() -> Vec<Operand> {
    vec![
        Operand::none(),
        Operand::r(br(3)),
        Operand::r(ar(1)),
        Operand::r(ir(2)),
        Operand::r(ir(9)),
        Operand::r(lr(1)),
        Operand::r(lr(6)),
        Operand::r(sr(1)),
        Operand::r(sr(9)),
        Operand::r(fr(2)),
        Operand::imm8(0x12),
        Operand::imm16(0x1234),
        Operand::imm32(0x1234_5678),
        Operand::imm_str(b"ab\0"),
        Operand::imm_str(b""),
        Operand::imm_str(&[0, 0xF7, 0xFF, 1]),
        idx(sr(2), 5),
        idx_reg(sr(2), br(3)),
        idx_reg_imm(sr(2), br(3), 7),
        slice(sr(2), 1, 2),
        slice_len_reg(sr(2), 1, br(4)),
        slice_idx_reg(sr(2), br(3), 2),
        slice_regs(sr(2), br(3), br(4)),
    ]
}

#[test]
fn register_codes_match_the_vm_table() {
    for r in all_regs() {
        assert_eq!(Reg::from_code(reg_code(r)).unwrap(), r, "{r:?}");
    }
}

#[test]
fn register_codes_are_unique() {
    let mut codes: Vec<u8> = all_regs().into_iter().map(reg_code).collect();
    let n = codes.len();
    codes.sort();
    codes.dedup();
    assert_eq!(codes.len(), n);
}

#[test]
#[should_panic(expected = "no code")]
fn float_register_above_seven_has_no_code() {
    reg_code(Reg::F(8));
}

#[test]
fn every_mnemonic_has_its_table_code() {
    for oc in OPCODES.iter() {
        assert_eq!(opcode(oc.name), oc.code, "{}", oc.name);
    }
}

#[test]
#[should_panic(expected = "unknown BEST/2 mnemonic")]
fn unknown_mnemonic_panics() {
    opcode("frobnicate");
}

#[test]
fn every_opcode_round_trips() {
    for oc in OPCODES.iter() {
        let mut a = Asm::new();
        a.op0(oc.name);
        let code = a.finish();
        let back = disassemble(&code.bytes).unwrap();
        assert_eq!(back, code.listing, "{}", oc.name);
        assert_eq!(back[0].name(), oc.name);
    }
}

#[test]
fn every_operand_mode_pair_round_trips() {
    let s = samples();
    let mut modes = std::collections::HashSet::new();
    for a0 in &s {
        for a1 in &s {
            modes.insert(a0.mode as u8);
            let bytes = encode_instr(opcode("nop"), a0, a1);
            let back = disassemble(&bytes).unwrap();
            assert_eq!(back.len(), 1);
            assert_eq!(&back[0].a0, a0);
            assert_eq!(&back[0].a1, a1);
            assert_eq!(back[0].len, bytes.len());
        }
    }
    assert_eq!(modes.len(), 16, "all 16 address modes are in the samples");
}

#[test]
fn head_byte_has_arg0_in_the_high_nibble() {
    let b = encode_instr(opcode("move"), &Operand::r(br(0)), &Operand::imm8(1));
    assert_eq!(b[0], 0x00);
    assert_eq!(b[1], (AddrMode::RegAb as u8) << 4 | AddrMode::Imm8 as u8);
    assert_eq!(&b[2..], &[0x00, 0x01]);
}

#[test]
fn string_literals_get_a_nul_and_windows_1252() {
    let op = "Küh".to_operand();
    assert_eq!(op.d1, OpData::Bytes(vec![b'K', 0xFC, b'h', 0]));
    assert_eq!(Bytes(&[1, 2]).to_operand().d1, OpData::Bytes(vec![1, 2]));
}

#[test]
fn forward_and_backward_jumps_resolve() {
    let mut a = Asm::new();
    a.label("top")
        .clear(br(0))
        .jz("end")
        .jump("top")
        .label("end")
        .eoj();
    let code = a.finish();
    let list = disassemble(&code.bytes).unwrap();
    assert_eq!(list, code.listing);
    assert_eq!(list[1].name(), "jz");
    assert_eq!(list[1].jump_target(), Some(code.labels["end"]));
    assert_eq!(list[2].jump_target(), Some(0));
    assert_eq!(code.labels["end"], list[3].offset);
}

#[test]
fn jump_with_second_operand() {
    let mut a = Asm::new();
    a.jmp_with("jt", "x", Imm8(19)).nop_label("x");
    let code = a.finish();
    let list = disassemble(&code.bytes).unwrap();
    assert_eq!(list[0].a1, Operand::imm8(19));
    assert_eq!(list[0].jump_target(), Some(code.labels["x"]));
}

#[test]
fn etag_is_a_near_jump_with_a_name() {
    let mut a = Asm::new();
    a.jmp_with("etag", "skip", "NAME").eoj().label("skip").eoj();
    let code = a.finish();
    let list = disassemble(&code.bytes).unwrap();
    assert_eq!(list[0].jump_target(), Some(list[2].offset));
}

trait NopLabel {
    fn nop_label(&mut self, l: &str) -> &mut Self;
}
impl NopLabel for Asm {
    fn nop_label(&mut self, l: &str) -> &mut Self {
        self.label(l).op0("nop")
    }
}

#[test]
#[should_panic(expected = "undefined label")]
fn undefined_label_panics() {
    let mut a = Asm::new();
    a.jump("nowhere");
    a.finish();
}

#[test]
#[should_panic(expected = "defined twice")]
fn duplicate_label_panics() {
    let mut a = Asm::new();
    a.label("x").label("x");
}

#[test]
#[should_panic(expected = "no near jump")]
fn plain_opcode_is_no_jump() {
    let mut a = Asm::new();
    a.jmp("move", "x");
}

#[test]
fn disassembler_reports_garbage() {
    assert!(
        disassemble(&[0xFF, 0x00])
            .unwrap_err()
            .contains("out of range")
    );
    assert!(disassemble(&[0x00]).unwrap_err().contains("truncated"));
    // arg0 wants a register byte that is not there
    assert!(
        disassemble(&[0x00, 0x20])
            .unwrap_err()
            .contains("truncated")
    );
    // a string longer than the code
    assert!(
        disassemble(&[0x39, 0x80, 0x05, 0x00, b'a'])
            .unwrap_err()
            .contains("truncated")
    );
    // register byte without a register
    assert!(disassemble(&[0x01, 0x20, 0x77]).is_err());
}

#[test]
fn comm_parameter_helpers() {
    let b = comm_params_u32(&[0x010F, 115_200]);
    assert_eq!(b, [0x0F, 0x01, 0, 0, 0x00, 0xC2, 0x01, 0x00]);
    let b = comm_params_u16(&[0x0001, 0x0102]);
    assert_eq!(b, [0x01, 0x00, 0x02, 0x01]);
}

#[test]
#[should_panic(expected = "32-bit")]
fn u32_parameters_need_a_wide_concept() {
    comm_params_u32(&[0x0001]);
}

#[test]
fn sugar_methods_emit_the_expected_opcodes() {
    let mut a = Asm::new();
    a.mov(br(0), Imm8(1))
        .clear(br(0))
        .comp(br(0), Imm8(1))
        .adds(br(0), Imm8(1))
        .subb(br(0), Imm8(1))
        .mult(ir(0), Imm8(2))
        .divs(ir(0), Imm8(2))
        .and(br(0), Imm8(1))
        .or(br(0), Imm8(1))
        .xor(br(0), Imm8(1))
        .scat(sr(1), sr(2))
        .strcat(sr(1), sr(2))
        .slen(ir(0), sr(1))
        .strlen(ir(0), sr(1))
        .strcmp(sr(1), sr(2))
        .fix2hex(sr(1), br(0))
        .fix2dez(sr(1), br(0))
        .fix2flt(fr(0), br(0))
        .a2flt(fr(0), "1.5")
        .fmul(fr(0), fr(0))
        .ergb("A", br(0))
        .ergw("A", ir(0))
        .ergd("A", lr(0))
        .ergc("A", br(0))
        .ergi("A", ir(0))
        .ergl("A", lr(0))
        .ergr("A", fr(0))
        .ergs("A", "x")
        .ergy("A", sr(1))
        .ergsysi("!INITIALISIERUNG", Imm8(0))
        .enewset()
        .settmr(1)
        .sett(2)
        .clrt()
        .eerr()
        .generr(250)
        .xconnect()
        .xhangup()
        .xsetpar(&comm_params_u32(&[0x010F]))
        .xawlen(&[1, -1])
        .xsend(sr(2), sr(1))
        .xsendf(sr(1))
        .xrequf(sr(2))
        .xstopf()
        .xreps(2)
        .tabset("T")
        .tabsetex("T", "base")
        .tabseek("C", "v")
        .tabseeku("C", br(0))
        .tabget(sr(1), "C")
        .tabline(br(0))
        .tabrows(br(0))
        .tabcols(br(0))
        .parl(lr(0), 1)
        .pars(sr(1), 1)
        .parn(br(0))
        .pary(sr(1))
        .eoj_status("OKAY");
    let code = a.finish();
    let names: Vec<&str> = code.listing.iter().map(Instr::name).collect();
    assert_eq!(
        names,
        [
            "move", "clear", "comp", "adds", "subb", "mult", "divs", "and", "or", "xor", "scat",
            "strcat", "slen", "strlen", "strcmp", "fix2hex", "fix2dez", "fix2flt", "a2flt", "fmul",
            "ergb", "ergw", "ergd", "ergc", "ergi", "ergl", "ergr", "ergs", "ergy", "ergsysi",
            "enewset", "settmr", "sett", "clrt", "eerr", "generr", "xconnect", "xhangup",
            "xsetpar", "xawlen", "xsend", "xsendf", "xrequf", "xstopf", "xreps", "tabset",
            "tabsetex", "tabseek", "tabseeku", "tabget", "tabline", "tabrows", "tabcols", "parl",
            "pars", "parn", "pary", "eoj"
        ]
    );
    assert_eq!(disassemble(&code.bytes).unwrap(), code.listing);
}
