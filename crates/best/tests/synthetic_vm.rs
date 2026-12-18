//! The VM against assembler output: the VM's own decoder (seen through its
//! trace) must agree with `testkit::asm`, and jobs written with the assembler
//! must compute what they should. No BMW data.

use std::sync::Arc;

use best::ops::OPCODES;
use best::{ErrorCode, ResultValue, Vm, VmError};
use sgbd::Sgbd;
use testkit::asm::*;
use testkit::{Asm, SgbdBuilder};

/// A VM with job `J` = `code` loaded, trace on.
fn vm_with(code: &Code) -> (Vm, u32) {
    let sgbd = Sgbd::parse(SgbdBuilder::program("t").job("J", code).build()).unwrap();
    let address = sgbd.jobs[0].address;
    let mut vm = Vm::new(Arc::new(sgbd));
    vm.trace = Some(Vec::new());
    (vm, address)
}

fn run(code: &Code) -> Vm {
    let (mut vm, _) = vm_with(code);
    vm.execute_job("J").expect("job runs");
    vm
}

fn expected_line(address: u32, name: &str, a0: &Operand, a1: &Operand) -> String {
    format!("{address:08X}: {name} {a0:?} {a1:?}")
}

fn samples() -> Vec<Operand> {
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
fn vm_decodes_every_operand_mode_pair_like_the_assembler() {
    for a0 in samples() {
        for a1 in samples() {
            let mut a = Asm::new();
            a.op("nop", a0.clone(), a1.clone()).eoj();
            let (mut vm, address) = vm_with(&a.finish());
            vm.execute_job("J").unwrap();
            let trace = vm.trace.unwrap();
            assert_eq!(trace[0], expected_line(address, "nop", &a0, &a1));
            assert_eq!(trace.len(), 2, "nop then eoj");
        }
    }
}

#[test]
fn vm_knows_every_opcode_name_and_number() {
    for oc in OPCODES.iter() {
        let mut a = Asm::new();
        a.op0(oc.name);
        let (mut vm, address) = vm_with(&a.finish());
        // Most opcodes fail without operands; the trace is written first.
        let _ = vm.execute_job("J");
        let trace = vm.trace.unwrap();
        assert_eq!(
            trace[0],
            expected_line(address, oc.name, &Operand::none(), &Operand::none()),
            "{:#04x}",
            oc.code
        );
    }
}

#[test]
fn near_jump_displacement_is_relative_to_the_next_instruction() {
    let mut a = Asm::new();
    a.jump("end").op0("nop").op0("nop").label("end").eoj();
    let code = a.finish();
    let (mut vm, address) = vm_with(&code);
    vm.execute_job("J").unwrap();
    let trace = vm.trace.unwrap();
    // The VM shows the absolute target in the trace.
    let target = address + code.labels["end"] as u32;
    assert_eq!(
        trace[0],
        expected_line(address, "jump", &Operand::imm32(target), &Operand::none())
    );
    // The two nops are skipped.
    assert_eq!(trace.len(), 2);
}

#[test]
fn opcode_outside_the_table_is_an_internal_error() {
    let (mut vm, _) = vm_with(&Code {
        bytes: vec![0xB8, 0x00],
        listing: vec![],
        labels: Default::default(),
    });
    let e = vm.execute_job("J").unwrap_err();
    assert!(
        matches!(&e, VmError::Internal(m) if m.contains("out of range")),
        "{e:?}"
    );
}

#[test]
fn code_that_ends_without_eoj_is_an_internal_error() {
    let mut a = Asm::new();
    a.op0("nop");
    let (mut vm, _) = vm_with(&a.finish());
    let e = vm.execute_job("J").unwrap_err();
    assert!(
        matches!(&e, VmError::Internal(m) if m.contains("past end")),
        "{e:?}"
    );
}

#[test]
fn unknown_job_and_unimplemented_opcode() {
    let mut a = Asm::new();
    a.op0("ret");
    let (mut vm, _) = vm_with(&a.finish());
    assert!(matches!(vm.execute_job("NOPE"), Err(VmError::JobNotFound(n)) if n == "NOPE"));
    assert!(matches!(
        vm.execute_job("j"),
        Err(VmError::NotImplemented("ret"))
    ));
}

fn text(vm: &Vm, name: &str) -> String {
    for set in vm.result_sets.iter() {
        if let Some(d) = set.get(name)
            && let ResultValue::Str(s) = &d.value
        {
            return s.clone();
        }
    }
    panic!("no string result {name}");
}

fn int(vm: &Vm, name: &str) -> i64 {
    for set in vm.result_sets.iter() {
        if let Some(d) = set.get(name)
            && let ResultValue::Int(v) = &d.value
        {
            return *v;
        }
    }
    panic!("no int result {name}");
}

#[test]
fn arithmetic_and_flags() {
    let mut a = Asm::new();
    a.mov(br(0), Imm8(200))
        .adds(br(0), Imm8(100)) // 300 wraps to 44, carry
        .ergb("SUM", br(0))
        .jmp("jc", "carry")
        .ergs("CARRY", "no")
        .jump("after")
        .label("carry")
        .ergs("CARRY", "yes")
        .label("after")
        .mov(ir(1), Imm16(1000))
        .mult(ir(1), Imm8(3))
        .ergw("PRODUCT", ir(1))
        .mov(lr(1), Imm32(100))
        .divs(lr(1), Imm8(7))
        .ergd("QUOTIENT", lr(1))
        .mov(br(9), Imm8(0xF0))
        .and(br(9), Imm8(0x3C))
        .ergb("AND", br(9))
        .or(br(9), Imm8(0x03))
        .ergb("OR", br(9))
        .xor(br(9), Imm8(0xFF))
        .ergb("XOR", br(9))
        .mov(br(8), Imm8(0xFE))
        .ergc("SIGNED8", br(8))
        .mov(ir(4), Imm16(0xFFFE))
        .ergi("SIGNED16", ir(4))
        .mov(lr(3), Imm32(0xFFFF_FFFE))
        .ergl("SIGNED32", lr(3))
        .eoj();
    let vm = run(&a.finish());
    assert_eq!(int(&vm, "SUM"), 44);
    assert_eq!(text(&vm, "CARRY"), "yes");
    assert_eq!(int(&vm, "PRODUCT"), 3000);
    assert_eq!(int(&vm, "QUOTIENT"), 14);
    assert_eq!(int(&vm, "AND"), 0x30);
    assert_eq!(int(&vm, "OR"), 0x33);
    assert_eq!(int(&vm, "XOR"), 0xCC);
    assert_eq!(int(&vm, "SIGNED8"), -2);
    assert_eq!(int(&vm, "SIGNED16"), -2);
    assert_eq!(int(&vm, "SIGNED32"), -2);
}

#[test]
fn division_by_zero_raises_bip_0007() {
    let mut a = Asm::new();
    a.mov(br(0), Imm8(5)).divs(br(0), Imm8(0)).eoj();
    let (mut vm, _) = vm_with(&a.finish());
    assert!(matches!(
        vm.execute_job("J"),
        Err(VmError::Raised(ErrorCode::EDIABAS_BIP_0007))
    ));
    assert_eq!(vm.error_code_last, ErrorCode::EDIABAS_BIP_0007);
}

#[test]
fn counting_loop() {
    let mut a = Asm::new();
    a.clear(br(0))
        .clear(br(1))
        .label("loop")
        .adds(br(1), br(0))
        .adds(br(0), Imm8(1))
        .comp(br(0), Imm8(10))
        .jnz("loop")
        .ergb("SUM", br(1))
        .ergb("COUNT", br(0))
        .eoj();
    let vm = run(&a.finish());
    assert_eq!(int(&vm, "SUM"), 45);
    assert_eq!(int(&vm, "COUNT"), 10);
}

#[test]
fn string_operations() {
    let mut a = Asm::new();
    a.mov(sr(1), "Hello")
        .strcat(sr(1), ", ")
        .strcat(sr(1), "world")
        .ergs("GREETING", sr(1))
        .strlen(br(0), sr(1))
        .ergb("LEN", br(0))
        .strcmp(sr(1), "Hello, world")
        .jz("differ")
        .ergs("EQUAL", "yes")
        .jump("next")
        .label("differ")
        .ergs("EQUAL", "no")
        .label("next")
        .mov(sr(2), Bytes(&[1, 2, 3]))
        .mov(sr(3), Bytes(&[4, 5]))
        .scat(sr(2), sr(3))
        .ergy("BYTES", sr(2))
        .slen(br(1), sr(2))
        .ergb("BYTES_LEN", br(1))
        .ergy("PART", slice(sr(2), 1, 3))
        .mov(br(2), idx(sr(2), 4))
        .ergb("FIFTH", br(2))
        .eoj();
    let vm = run(&a.finish());
    assert_eq!(text(&vm, "GREETING"), "Hello, world");
    assert_eq!(int(&vm, "LEN"), 12);
    assert_eq!(text(&vm, "EQUAL"), "yes");
    let bytes = vm.result_sets[0].get("BYTES").unwrap();
    assert_eq!(bytes.value, ResultValue::Bytes(vec![1, 2, 3, 4, 5]));
    assert_eq!(int(&vm, "BYTES_LEN"), 5);
    assert_eq!(
        vm.result_sets[0].get("PART").unwrap().value,
        ResultValue::Bytes(vec![2, 3, 4])
    );
    assert_eq!(int(&vm, "FIFTH"), 5);
}

#[test]
fn string_register_overflow_raises_bip_0001() {
    // Array size 16: the register holds 15 bytes plus the terminator.
    let sgbd = Sgbd::parse(
        SgbdBuilder::program("t")
            .array_size(16)
            .job("J", {
                let mut a = Asm::new();
                a.mov(sr(1), "0123456789ABCDEF-too-long").eoj();
                a.finish()
            })
            .build(),
    )
    .unwrap();
    let mut vm = Vm::new(Arc::new(sgbd));
    assert!(matches!(
        vm.execute_job("J"),
        Err(VmError::Raised(ErrorCode::EDIABAS_BIP_0001))
    ));
    assert_eq!(vm.array_max_buf_size(), 16);
    assert_eq!(vm.array_max_size(), 15);
}

#[test]
fn trapped_errors_continue_untrapped_ones_raise() {
    let mut a = Asm::new();
    // BIP_0007 has no trap bit mask entry that this mask covers: raised
    a.settmr(NO_BIT)
        .mov(br(0), Imm8(1))
        .divs(br(0), Imm8(0))
        .eoj();
    let (mut vm, _) = vm_with(&a.finish());
    assert!(vm.execute_job("J").is_err());

    // A table error (BIP_0010, bit 10) trapped by mask and tested by jt.
    let mut a = Asm::new();
    a.settmr(1 << 10)
        .tabset("NOPE")
        .jt("trapped")
        .ergs("R", "not trapped")
        .eoj()
        .label("trapped")
        .clrt()
        .ergs("R", "trapped")
        .eoj();
    let (mut vm, _) = vm_with(&a.finish());
    vm.execute_job("J").unwrap();
    assert_eq!(text(&vm, "R"), "trapped");
    assert_eq!(vm.error_trap_bit_nr, -1);
}

/// Mask that traps nothing the test provokes.
const NO_BIT: u32 = 1;

#[test]
fn sett_and_jt_with_a_bit_number() {
    let mut a = Asm::new();
    a.sett(5)
        .jmp_with("jt", "hit", Imm8(5))
        .ergs("R", "miss")
        .eoj()
        .label("hit")
        .ergs("R", "hit")
        .eoj();
    let vm = run(&a.finish());
    assert_eq!(text(&vm, "R"), "hit");
}

#[test]
fn generr_raises_the_given_code() {
    let mut a = Asm::new();
    a.generr(ErrorCode::EDIABAS_RUN_0003 as u32).eoj();
    let (mut vm, _) = vm_with(&a.finish());
    assert!(matches!(
        vm.execute_job("J"),
        Err(VmError::Raised(ErrorCode::EDIABAS_RUN_0003))
    ));
    // out of range: BIP_0001
    let mut a = Asm::new();
    a.generr(7).eoj();
    let (mut vm, _) = vm_with(&a.finish());
    assert!(matches!(
        vm.execute_job("J"),
        Err(VmError::Raised(ErrorCode::EDIABAS_BIP_0001))
    ));
}

#[test]
fn eerr_raises_the_trapped_error() {
    let mut a = Asm::new();
    a.settmr(1 << 10).tabset("NOPE").eerr().eoj();
    let (mut vm, _) = vm_with(&a.finish());
    assert!(matches!(
        vm.execute_job("J"),
        Err(VmError::Raised(ErrorCode::EDIABAS_BIP_0010))
    ));
}

#[test]
fn results_keep_one_value_per_name_and_sets_split_on_enewset() {
    let mut a = Asm::new();
    a.ergb("A", Imm8(1))
        .ergb("A", Imm8(2)) // replaces
        .enewset()
        .enewset() // empty set: no effect
        .ergs("B", "x")
        .eoj();
    let vm = run(&a.finish());
    assert_eq!(vm.result_sets.len(), 2);
    assert_eq!(int(&vm, "A"), 2);
    assert_eq!(vm.result_sets[0].0.len(), 1);
}

#[test]
fn eoj_status_and_ergsysi() {
    let mut a = Asm::new();
    a.ergsysi("MY_SYS", Imm16(77))
        .ergsysi("!INITIALISIERUNG", Imm8(1))
        .eoj_status("SOME_STATUS");
    let vm = run(&a.finish());
    assert_eq!(vm.result_job_status, "SOME_STATUS");
    assert!(vm.request_init);
    assert_eq!(
        vm.sys_results.get("MY_SYS").unwrap().value,
        ResultValue::Int(77)
    );
}

#[test]
fn etag_skips_results_that_were_not_requested() {
    let mut a = Asm::new();
    a.jmp_with("etag", "skip_a", "A")
        .ergs("A", "a")
        .label("skip_a")
        .jmp_with("etag", "skip_b", "B")
        .ergs("B", "b")
        .label("skip_b")
        .eoj();
    let code = a.finish();
    let (mut vm, _) = vm_with(&code);
    vm.requested_results = vec!["B".into()];
    vm.execute_job("J").unwrap();
    assert!(vm.result_sets[0].get("A").is_none());
    assert!(vm.result_sets[0].get("B").is_some());
    assert!(vm.is_result_requested("b"));
    assert!(!vm.is_result_requested("A"));

    let (mut vm, _) = vm_with(&code);
    vm.execute_job("J").unwrap();
    assert!(vm.result_sets[0].get("A").is_some());
    assert!(vm.is_result_requested("anything"));
}

#[test]
fn arguments_as_numbers_strings_and_bytes() {
    let mut a = Asm::new();
    a.parn(br(0))
        .ergb("COUNT", br(0))
        .parl(lr(1), 2)
        .ergd("SECOND", lr(1))
        .pars(sr(1), 3)
        .ergs("THIRD", sr(1))
        .parl(lr(2), 9)
        .jz("missing")
        .ergs("NINTH", "present")
        .eoj()
        .label("missing")
        .ergs("NINTH", "missing")
        .eoj();
    let (mut vm, _) = vm_with(&a.finish());
    vm.args.binary = b"12;0x20;abc".to_vec();
    vm.execute_job("J").unwrap();
    assert_eq!(int(&vm, "COUNT"), 3);
    assert_eq!(int(&vm, "SECOND"), 0x20);
    assert_eq!(text(&vm, "THIRD"), "abc");
    assert_eq!(text(&vm, "NINTH"), "missing");

    // binary arguments
    let mut a = Asm::new();
    a.pary(sr(1)).ergy("RAW", sr(1)).eoj();
    let (mut vm, _) = vm_with(&a.finish());
    vm.args.binary = vec![1, 2, 3];
    vm.execute_job("J").unwrap();
    assert_eq!(
        vm.result_sets[0].get("RAW").unwrap().value,
        ResultValue::Bytes(vec![1, 2, 3])
    );
}

#[test]
fn standard_jobs_read_the_std_arguments() {
    let mut a = Asm::new();
    a.pars(sr(1), 1).ergs("A", sr(1)).eoj();
    let (mut vm, _) = vm_with(&a.finish());
    vm.args.binary = b"normal".to_vec();
    vm.args.binary_std = b"standard".to_vec();
    vm.job_std = true;
    vm.execute_job("J").unwrap();
    assert_eq!(text(&vm, "A"), "standard");
    assert_eq!(vm.active_arg_binary(), b"standard");
    vm.job_std = false;
    assert_eq!(vm.active_arg_strings(), ["normal"]);
}

#[test]
fn floats() {
    let mut a = Asm::new();
    a.a2flt(fr(0), "2.5")
        .a2flt(fr(1), "4")
        .fmul(fr(0), fr(1))
        .ergr("TIMES", fr(0))
        .mov(br(0), Imm8(0xFB)) // -5 as signed byte
        .fix2flt(fr(2), br(0))
        .ergr("FIX", fr(2))
        .op("flt2fix", lr(1), fr(0))
        .ergd("BACK", lr(1))
        .op("fadd", fr(0), fr(1))
        .ergr("SUM", fr(0))
        .op("fsub", fr(0), fr(1))
        .op("fdiv", fr(0), fr(1))
        .ergr("QUOT", fr(0))
        .op("flt2a", sr(1), fr(0))
        .ergs("TEXT", sr(1))
        .eoj();
    let vm = run(&a.finish());
    let float = |n: &str| match vm.result_sets[0].get(n).unwrap().value {
        ResultValue::Float(f) => f,
        ref o => panic!("{o:?}"),
    };
    assert_eq!(float("TIMES"), 10.0);
    assert_eq!(float("FIX"), -5.0);
    assert_eq!(int(&vm, "BACK"), 10);
    assert_eq!(float("SUM"), 14.0);
    assert_eq!(float("QUOT"), 2.5);
    assert_eq!(text(&vm, "TEXT"), "2.5");
}

#[test]
fn conversions() {
    let mut a = Asm::new();
    a.mov(ir(1), Imm16(0xFFD6))
        .fix2dez(sr(1), ir(1))
        .ergs("DEZ", sr(1))
        .fix2hex(sr(2), ir(1))
        .ergs("HEX", sr(2))
        .op("ufix2dez", sr(3), ir(1))
        .ergs("UDEZ", sr(3))
        .op("a2fix", lr(1), "0x1F")
        .ergd("PARSED", lr(1))
        .eoj();
    let vm = run(&a.finish());
    assert_eq!(text(&vm, "DEZ"), "-42");
    assert_eq!(text(&vm, "HEX"), "0xFFD6");
    assert_eq!(text(&vm, "UDEZ"), "65494");
    assert_eq!(int(&vm, "PARSED"), 31);
}

#[test]
fn stack_push_pop() {
    let mut a = Asm::new();
    a.op1("push", Imm16(0x1234))
        .op1("push", Imm8(7))
        .op1("pop", br(0))
        .op1("pop", ir(1))
        .ergb("B", br(0))
        .ergw("W", ir(1))
        .op0("pushf")
        .op0("popf")
        .eoj();
    let vm = run(&a.finish());
    assert_eq!(int(&vm, "B"), 7);
    assert_eq!(int(&vm, "W"), 0x1234);
    assert!(vm.stack.is_empty());
}

#[test]
fn tables_in_the_loaded_sgbd() {
    let sgbd = Sgbd::parse(
        SgbdBuilder::program("t")
            .table(
                "T",
                &["KEY", "TEXT"],
                &[&["1", "eins"], &["0x02", "zwei"], &["9", "default"]],
            )
            .job("J", {
                let mut a = Asm::new();
                a.tabset("T")
                    .tabrows(br(0))
                    .tabcols(br(1))
                    .ergb("ROWS", br(0))
                    .ergb("COLS", br(1))
                    .tabseeku("KEY", Imm8(2))
                    .tabget(sr(1), "TEXT")
                    .ergs("FOUND", sr(1))
                    .tabseek("KEY", "nothing")
                    .jz("miss")
                    .ergs("SEEK", "found")
                    .eoj()
                    .label("miss")
                    .tabget(sr(1), "TEXT")
                    .ergs("SEEK", sr(1))
                    .tabline(Imm8(0))
                    .tabget(sr(1), "KEY")
                    .ergs("LINE0", sr(1))
                    .eoj();
                a.finish()
            })
            .build(),
    )
    .unwrap();
    let mut vm = Vm::new(Arc::new(sgbd));
    vm.execute_job("J").unwrap();
    assert_eq!(int(&vm, "ROWS"), 4, "three rows plus the header");
    assert_eq!(int(&vm, "COLS"), 2);
    assert_eq!(text(&vm, "FOUND"), "zwei");
    // A miss selects the last row.
    assert_eq!(text(&vm, "SEEK"), "default");
    assert_eq!(text(&vm, "LINE0"), "1");
}

#[test]
fn table_errors() {
    for (build, code) in [
        // unknown table
        (
            Box::new(|a: &mut Asm| {
                a.tabset("NOPE");
            }) as Box<dyn Fn(&mut Asm)>,
            ErrorCode::EDIABAS_BIP_0010,
        ),
        // seek without a table
        (
            Box::new(|a: &mut Asm| {
                a.tabseek("A", "x");
            }),
            ErrorCode::EDIABAS_BIP_0010,
        ),
        // get without a table
        (
            Box::new(|a: &mut Asm| {
                a.tabget(sr(1), "A");
            }),
            ErrorCode::EDIABAS_BIP_0010,
        ),
        // base file that is not there
        (
            Box::new(|a: &mut Asm| {
                a.tabsetex("T", "nobase");
            }),
            ErrorCode::EDIABAS_SYS_0002,
        ),
    ] {
        let mut a = Asm::new();
        build(&mut a);
        a.eoj();
        let (mut vm, _) = vm_with(&a.finish());
        assert!(
            matches!(vm.execute_job("J"), Err(VmError::Raised(c)) if c == code),
            "{code:?}"
        );
    }
}

#[test]
fn set_error_and_raise_error_follow_the_job_state() {
    let mut vm = Vm::for_test();
    vm.set_error(ErrorCode::EDIABAS_ERR_NONE).unwrap();
    assert_eq!(vm.error_trap_bit_nr, -1);

    vm.error_trap_mask = 1 << ErrorCode::EDIABAS_IFH_0009.trap_bit();
    assert!(vm.set_error(ErrorCode::EDIABAS_IFH_0009).is_ok());
    assert_eq!(vm.error_trap_bit_nr, 19);

    let e = vm.set_error(ErrorCode::EDIABAS_IFH_0006).unwrap_err();
    assert!(matches!(e, VmError::Raised(ErrorCode::EDIABAS_IFH_0006)));
    assert_eq!(vm.error_code_last, ErrorCode::EDIABAS_IFH_0006);

    // While the exit job runs, every error becomes SYS_0018.
    vm.job_std_exit = true;
    let e = vm.set_error(ErrorCode::EDIABAS_IFH_0006).unwrap_err();
    assert!(matches!(e, VmError::Raised(ErrorCode::EDIABAS_SYS_0018)));
}

#[test]
fn config_property_is_case_insensitive() {
    let mut vm = Vm::for_test();
    vm.config.insert("EcuPath".into(), "/x".into());
    assert_eq!(vm.config_property("ECUPATH"), Some("/x"));
    assert_eq!(vm.config_property("nope"), None);
}

#[test]
fn set_sgbd_replaces_the_code_source() {
    let mut vm = Vm::for_test();
    let sgbd = Sgbd::parse(
        SgbdBuilder::program("t")
            .array_size(64)
            .job("J", {
                let mut a = Asm::new();
                a.ergs("X", "y").eoj();
                a.finish()
            })
            .build(),
    )
    .unwrap();
    vm.set_sgbd(Arc::new(sgbd));
    vm.execute_job("J").unwrap();
    assert_eq!(vm.array_max_buf_size(), 64);
}

#[test]
fn wait_and_clock_opcodes_run() {
    let mut a = Asm::new();
    a.op1("wait", Imm8(0))
        .op1("gettmr", lr(1))
        .op("sett", Imm8(1), Nothing)
        .op0("clrt")
        .op1("ticks", lr(2))
        .eoj();
    let (mut vm, _) = vm_with(&a.finish());
    // Some of these need operands this crate does not fake; the run must not panic.
    let _ = vm.execute_job("J");
}
