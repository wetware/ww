//! Exercise ordinary imported code with the image prelude and real command
//! limits. Fixture exports are internal probes, outside the FHS inventory.
use super::super::linked::compile;
use super::oracle::{run_module, Event::*};
use std::time::Instant;
use wasmtime::{Config, Engine, Module};

const HEX: &str = include_str!("source/Hex.glia");

fn probe(name: &str, library: &str, body: &str, expected: impl Fn(u8) -> Vec<u8>) {
    let source = format!(
        "let emit n = Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 n)
         let main () = match perform IO::read_byte () {{
           case None -> ()
           case Some byte -> let x = Byte::to_i32 byte in {body}
         }}"
    );
    let start = Instant::now();
    let wat = compile(&source, &[(name, library)]);
    let compile_us = start.elapsed().as_micros();
    // These scalar commands need only the fixed byte I/O scratch space.
    for op in ["memory.grow", "array.new", "struct.new"] {
        assert!(!wat.contains(op), "{name} emitted {op}");
    }
    let engine = Engine::new(Config::new().consume_fuel(true)).unwrap();
    let bytes = wat::parse_str(&wat).unwrap();
    let module = Module::from_binary(&engine, &bytes).unwrap();
    let mut fuel = 0;
    let start = Instant::now();
    for x in 0..=255 {
        let (status, events, used) = run_module(&module, &[&[x]], -1, false);
        let mut want = vec![Read(1)];
        want.extend(expected(x).into_iter().map(Write));
        assert_eq!((status, events), (0, want), "{name} {x}");
        fuel += used;
    }
    eprintln!("{name} source={} core={} both_planners_us={compile_us} fuel_256={fuel} fresh_instances_us={}", library.len(), bytes.len(), start.elapsed().as_micros());
    let (status, events, _) = run_module(&module, &[], -1, false);
    assert_eq!((status, events), (1, vec![Read(-1)]));
    let (status, events, _) = run_module(&module, &[], 0, false);
    assert_eq!((status, events), (0, vec![Read(0)]));
    let (status, events, _) = run_module(&module, &[&[255]], -1, true);
    assert_eq!(
        (status, events),
        (1, vec![Read(1), Write(expected(255)[0])])
    );
}

#[test]
fn hex() {
    for case in ["lower", "upper"] {
        let body = format!(
            "let h = Hex::high x in
             let _ = emit (Hex::{case} h) in
             emit (Hex::{case} (x - 16 * h))"
        );
        probe("Hex", HEX, &body, |x| {
            if case == "lower" {
                format!("{x:02x}")
            } else {
                format!("{x:02X}")
            }
            .into_bytes()
        });
    }
    probe("Hex", HEX, "emit (1 + Hex::value x)", |x| {
        vec![(x as char).to_digit(16).map_or(0, |v| v as u8 + 1)]
    });
}

#[test]
fn base64_alphabets() {
    for url in [false, true] {
        let alphabet = if url {
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
        } else {
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        };
        let body = format!(
            "let _ = emit (1 + Base64::value {url} x) in
             if x < 64 then emit (Base64::digit {url} x) else ()"
        );
        probe("Base64", include_str!("source/Base64.glia"), &body, |x| {
            let mut out = vec![alphabet
                .iter()
                .position(|&b| b == x)
                .map_or(0, |n| n as u8 + 1)];
            if let Some(&b) = alphabet.get(x as usize) {
                out.push(b);
            }
            out
        });
    }
}

#[test]
fn endian_words() {
    for (name, library, weight, constant) in [
        (
            "BigEndian",
            include_str!("source/BigEndian.glia"),
            16777216,
            0x0180ff,
        ),
        (
            "LittleEndian",
            include_str!("source/LittleEndian.glia"),
            1,
            i32::from_le_bytes([0, 1, 128, 255]),
        ),
    ] {
        let body = format!(
            "if {name}::word x 1 128 255 == x * {weight} + ({constant}) then emit x else ()"
        );
        probe(name, library, &body, |x| vec![x]);
    }
}

#[test]
fn varint_groups() {
    let source = include_str!("source/Varint.glia");
    for limit in [16, 2] {
        let body = format!("emit (3 + Varint::group {limit} false x)");
        probe("Varint", source, &body, |x| {
            vec![match x {
                0 => 0,
                n if n >= limit => 1,
                n => n + 3,
            }]
        });
    }
    probe(
        "Varint",
        source,
        "let _ = emit (Varint::zigzag (x - 128)) in
         let _ = emit (3 + Varint::group 256 true 0) in
         let _ = emit (3 + Varint::group 16 false (-1)) in
         if Varint::join 255 x == 127 + x * 128 && Varint::join 128 x == x * 128 then emit x else ()",
        |x| vec![((x << 1) ^ if x < 128 { 255 } else { 0 }), 3, 2, x],
    );
}

#[test]
fn unused_codec_modules_add_no_core_code() {
    let modules = [
        ("Hex", HEX),
        ("Base64", include_str!("source/Base64.glia")),
        ("BigEndian", include_str!("source/BigEndian.glia")),
        ("LittleEndian", include_str!("source/LittleEndian.glia")),
        ("Varint", include_str!("source/Varint.glia")),
    ];
    let baseline_source = r#"let main () =
  match perform IO::read_byte () {
    case None -> ()
    case Some b ->
      let x = Byte::to_i32 b in
      let _ = Option::fold () (func c -> perform IO::write_byte c)
        (Byte::of_i32 x) in
      ()
  }"#;
    let referenced = r#"let main () =
  match perform IO::read_byte () {
    case None -> ()
    case Some b ->
      let h = Hex::high (Byte::to_i32 b) in
      let _ = Option::fold () (func c -> perform IO::write_byte c)
        (Byte::of_i32 h) in
      ()
  }"#;
    let baseline = compile(baseline_source, &[]);
    let unused = compile(baseline_source, &modules);
    assert_eq!(baseline, unused);
    let used = compile(referenced, &modules);
    assert_ne!(baseline, used);
    let baseline_bytes = wat::parse_str(&baseline).unwrap().len();
    let unused_bytes = wat::parse_str(&unused).unwrap().len();
    let used_bytes = wat::parse_str(&used).unwrap().len();
    assert_eq!(baseline_bytes, unused_bytes);
    assert!(used_bytes > baseline_bytes);
    eprintln!(
        "codec unused_modules baseline={baseline_bytes} unused={unused_bytes} used_hex={used_bytes}"
    );
}
