//! Execute full ordinary Glia codec algorithm fixtures against independent
//! Rust reference models. Input and output use byte lists so these tests can
//! run before Bytes buffers and dynamic String construction are available.
use super::super::linked::compile;
use super::oracle::{run_module, Event::*};
use wasmtime::{Config, Engine, Module};

const HEX: &str = include_str!("source/Hex.glia");
const BASE64: &str = include_str!("source/Base64.glia");

struct Runner {
    module: Module,
    core_bytes: usize,
}

impl Runner {
    fn new(source: &str, modules: &[(&str, &str)]) -> Self {
        let wat = compile(source, modules);
        let engine = Engine::new(Config::new().consume_fuel(true)).unwrap();
        let bytes = wat::parse_str(&wat).unwrap();
        let core_bytes = bytes.len();
        let module = Module::from_binary(&engine, &bytes).unwrap();
        Self { module, core_bytes }
    }

    fn run(&self, input: &[u8], fail_write: bool) -> (i32, Vec<u8>, u64) {
        let chunks: Vec<&[u8]> = input.chunks(4096).collect();
        let (status, events, fuel) = run_module(&self.module, &chunks, 0, fail_write);
        let out = events
            .into_iter()
            .filter_map(|event| match event {
                Write(byte) => Some(byte),
                Read(_) => None,
            })
            .collect();
        (status, out, fuel)
    }
}

const IO_HELPERS: &str = r#"
let rec reverse acc xs =
  match xs {
    case [] -> acc
    case [x, ..rest] -> reverse [x, ..acc] rest
  }
let rec read acc =
  match perform IO::read_byte () {
    case None -> reverse [] acc
    case Some b -> read [Byte::to_i32 b, ..acc]
  }
let rec emit xs =
  match xs {
    case [] -> ()
    case [x, ..rest] ->
      let _ = Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 x) in
      emit rest
  }
"#;

fn encode_runner(call: &str, module: &str, library: &str) -> Runner {
    let source =
        format!("{IO_HELPERS}\nlet main () = let encoded = {call} (read []) in emit encoded\n");
    Runner::new(&source, &[(module, library)])
}

fn decode_runner(call: &str, module: &str, library: &str) -> Runner {
    let source = format!(
        r#"{IO_HELPERS}
let rec div256 q n = if n >= 256 then div256 (q + 1) (n - 256) else (q, n)
let main () =
  let input = read [] in
  match {call} input {{
    case {module}::Decoded bytes -> let _ = emit [0] in emit bytes
    case {module}::Invalid offset ->
      let (hi, lo) = div256 0 offset in
      emit [1, hi, lo]
  }}
"#
    );
    Runner::new(&source, &[(module, library)])
}

fn decode_result(out: &[u8]) -> Result<Vec<u8>, i32> {
    let Some((&tag, rest)) = out.split_first() else {
        panic!("decode command produced no result");
    };
    match tag {
        0 => Ok(rest.to_vec()),
        1 => {
            assert_eq!(rest.len(), 2, "invalid result must encode one offset");
            Err(i32::from(rest[0]) * 256 + i32::from(rest[1]))
        }
        other => panic!("unexpected decode result tag {other}"),
    }
}

fn hex_expected(data: &[u8], upper: bool) -> Vec<u8> {
    data.iter()
        .flat_map(|byte| {
            if upper {
                format!("{byte:02X}")
            } else {
                format!("{byte:02x}")
            }
            .into_bytes()
        })
        .collect()
}

fn base64_expected(encoding: &str, data: &[u8]) -> Vec<u8> {
    const COMMON: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let url = encoding.contains("url");
    let padded = !encoding.starts_with("raw_");
    let mut alphabet = COMMON.to_vec();
    alphabet.extend_from_slice(if url { b"-_" } else { b"+/" });
    let mut out = Vec::new();
    for chunk in data.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(alphabet[usize::from(b0 >> 2)]);
        out.push(alphabet[usize::from(((b0 & 3) << 4) | (b1 >> 4))]);
        if chunk.len() > 1 {
            out.push(alphabet[usize::from(((b1 & 15) << 2) | (b2 >> 6))]);
        } else if padded {
            out.push(b'=');
        }
        if chunk.len() > 2 {
            out.push(alphabet[usize::from(b2 & 63)]);
        } else if padded {
            out.push(b'=');
        }
    }
    out
}

fn payloads() -> Vec<Vec<u8>> {
    let mut out = vec![
        b"".to_vec(),
        b"f".to_vec(),
        b"fo".to_vec(),
        b"foo".to_vec(),
        b"foob".to_vec(),
        b"fooba".to_vec(),
        b"foobar".to_vec(),
        b"\xfb\xff".to_vec(),
    ];
    for byte in 0..=255u8 {
        out.push(vec![byte]);
    }
    out.push((0..=255u8).collect());
    out.push([(0..=255u8).collect::<Vec<_>>(), vec![0, 255]].concat());
    let mut state = 0x0123_4567_89ab_cdefu64;
    let mut next = || {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = state;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    };
    for length in [
        0, 1, 2, 3, 4, 5, 7, 8, 15, 16, 31, 32, 63, 64, 255, 256, 1023, 4096,
    ] {
        out.push((0..length).map(|_| next() as u8).collect());
    }
    out
}

fn assert_write_failure(runner: &Runner, input: &[u8], first: u8) {
    let (status, out, _) = runner.run(input, true);
    assert_eq!(status, 1);
    assert_eq!(out, vec![first]);
}

#[test]
fn hex_encodes_every_payload_and_byte() {
    for (case, call) in [
        ("lower", "Hex::encode_lower"),
        ("upper", "Hex::encode_upper"),
    ] {
        let runner = encode_runner(call, "Hex", HEX);
        let mut fuel = 0;
        for payload in payloads() {
            let (status, out, used) = runner.run(&payload, false);
            assert_eq!(status, 0);
            assert_eq!(
                out,
                hex_expected(&payload, case == "upper"),
                "hex {case} {}",
                payload.len()
            );
            fuel += used;
        }
        assert_write_failure(&runner, b"hello", b'6');
        let large = payloads().into_iter().max_by_key(Vec::len).unwrap();
        let (status, out, large_fuel) = runner.run(&large, false);
        assert_eq!(status, 0);
        assert_eq!(out, hex_expected(&large, case == "upper"));
        eprintln!(
            "codec fixture Hex {case} core={} fuel={fuel} largest_payload={} largest_fuel={large_fuel}",
            runner.core_bytes,
            large.len()
        );
    }
}

#[test]
fn hex_decodes_strictly_and_reports_offsets() {
    let runner = decode_runner("Hex::decode_list", "Hex", HEX);
    let mut fuel = 0;
    for payload in payloads() {
        for text in [hex_expected(&payload, false), hex_expected(&payload, true)] {
            let (status, out, used) = runner.run(&text, false);
            assert_eq!(status, 0);
            assert_eq!(decode_result(&out), Ok(payload.clone()));
            fuel += used;
        }
    }
    for (input, offset) in [
        (&b"0"[..], 1),
        (&b"abc"[..], 3),
        (&b"a"[..], 1),
        (&b"0xff"[..], 1),
        (&b"0Xff"[..], 1),
        (&b"ff 0"[..], 2),
        (&b"ff\r\n"[..], 2),
        (&b"00\xff"[..], 2),
        (&b"\xff0"[..], 0),
        (&b"\xff"[..], 0),
    ] {
        let (status, out, used) = runner.run(input, false);
        assert_eq!(status, 0, "hex invalid {input:?}");
        assert_eq!(decode_result(&out), Err(offset), "hex {input:?}");
        fuel += used;
    }
    for byte in 0..=255u8 {
        let input = [byte, b'0'];
        let (status, out, _) = runner.run(&input, false);
        assert_eq!(status, 0);
        let digit = match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        };
        assert_eq!(
            decode_result(&out),
            digit.map(|d| vec![d * 16]).ok_or(0),
            "hex byte {byte}"
        );
    }
    let large = payloads().into_iter().max_by_key(Vec::len).unwrap();
    let text = hex_expected(&large, false);
    let (status, out, large_fuel) = runner.run(&text, false);
    assert_eq!(status, 0);
    assert_eq!(decode_result(&out), Ok(large));
    eprintln!(
        "codec fixture Hex decode core={} fuel_valid_and_listed_malformed={fuel} largest_input={} largest_input_fuel={large_fuel}",
        runner.core_bytes,
        text.len()
    );
}

#[test]
fn base64_encodes_all_configurations() {
    for (encoding, constructor) in [
        ("standard", "Standard"),
        ("raw_standard", "RawStandard"),
        ("url", "Url"),
        ("raw_url", "RawUrl"),
    ] {
        let call = format!("Base64::encode_list Base64::{constructor}");
        let runner = encode_runner(&call, "Base64", BASE64);
        let mut fuel = 0;
        for payload in payloads() {
            let (status, out, used) = runner.run(&payload, false);
            assert_eq!(status, 0);
            assert_eq!(
                out,
                base64_expected(encoding, &payload),
                "base64 {encoding} {}",
                payload.len()
            );
            fuel += used;
        }
        assert_write_failure(
            &runner,
            b"hello",
            *base64_expected(encoding, b"hello").first().unwrap(),
        );
        let large = payloads().into_iter().max_by_key(Vec::len).unwrap();
        let (status, out, large_fuel) = runner.run(&large, false);
        assert_eq!(status, 0);
        assert_eq!(out, base64_expected(encoding, &large));
        eprintln!(
            "codec fixture Base64 {encoding} core={} fuel={fuel} largest_payload={} largest_fuel={large_fuel}",
            runner.core_bytes,
            large.len()
        );
    }
}

#[test]
fn base64_decodes_strictly_and_reports_offsets() {
    for (encoding, constructor) in [
        ("standard", "Standard"),
        ("raw_standard", "RawStandard"),
        ("url", "Url"),
        ("raw_url", "RawUrl"),
    ] {
        let call = format!("Base64::decode_list Base64::{constructor}");
        let runner = decode_runner(&call, "Base64", BASE64);
        let mut fuel = 0;
        for payload in payloads() {
            let text = base64_expected(encoding, &payload);
            let (status, out, used) = runner.run(&text, false);
            assert_eq!(status, 0);
            assert_eq!(
                decode_result(&out),
                Ok(payload.clone()),
                "base64 {encoding} {}",
                payload.len()
            );
            fuel += used;
        }
        let padded = !encoding.starts_with("raw_");
        let invalid: Vec<(&[u8], i32)> = vec![
            (b"A", 1),
            (b"====", 0),
            (b"A===", 1),
            (b"AAAA=", 4),
            (b"Zg==AA==", if padded { 4 } else { 2 }),
            (b"Zg=A", if padded { 3 } else { 2 }),
        ];
        for (input, offset) in invalid {
            let (status, out, used) = runner.run(input, false);
            assert_eq!(status, 0, "base64 invalid {encoding} {input:?}");
            assert_eq!(
                decode_result(&out),
                Err(offset),
                "base64 {encoding} {input:?}"
            );
            fuel += used;
        }
        if padded {
            for (input, offset) in [
                (&b"Zg==="[..], 4),
                (&b"Zg="[..], 3),
                (&b"Zg"[..], 2),
                (&b"Zm8"[..], 3),
                (&b"AA=A"[..], 3),
                (&b"AAAA\n"[..], 4),
            ] {
                let (status, out, used) = runner.run(input, false);
                assert_eq!(status, 0);
                assert_eq!(
                    decode_result(&out),
                    Err(offset),
                    "base64 {encoding} {input:?}"
                );
                fuel += used;
            }
        } else {
            for (input, offset) in [(&b"Zg=="[..], 2), (&b"Zm8="[..], 3)] {
                let (status, out, used) = runner.run(input, false);
                assert_eq!(status, 0);
                assert_eq!(
                    decode_result(&out),
                    Err(offset),
                    "base64 {encoding} {input:?}"
                );
                fuel += used;
            }
        }
        for byte in b" \t\r\n\x0b\x0c\x00\xff" {
            let mut input = b"AAAAA".to_vec();
            input.push(*byte);
            input.extend_from_slice(b"AA");
            let (status, out, used) = runner.run(&input, false);
            assert_eq!(status, 0);
            assert_eq!(
                decode_result(&out),
                Err(5),
                "base64 {encoding} symbol {byte}"
            );
            fuel += used;
        }
        let wrong = if encoding.contains("url") {
            b"+/8="
        } else {
            b"-_8="
        };
        let wrong = if padded {
            wrong.to_vec()
        } else {
            wrong[..2].to_vec()
        };
        let (status, out, used) = runner.run(&wrong, false);
        assert_eq!(status, 0);
        assert_eq!(decode_result(&out), Err(0));
        fuel += used;
        let large = payloads().into_iter().max_by_key(Vec::len).unwrap();
        let text = base64_expected(encoding, &large);
        let (status, out, large_fuel) = runner.run(&text, false);
        assert_eq!(status, 0);
        assert_eq!(decode_result(&out), Ok(large));
        eprintln!(
            "codec fixture Base64 {encoding} decode core={} fuel_valid_and_listed_malformed={fuel} largest_input={} largest_input_fuel={large_fuel}",
            runner.core_bytes,
            text.len()
        );
    }
}

#[test]
fn long_malformed_inputs_report_high_offset_bytes() {
    fn invalid(runner: &Runner, input: &[u8], offset: i32) {
        let (status, out, _) = runner.run(input, false);
        assert_eq!(status, 0);
        assert_eq!(
            decode_result(&out),
            Err(offset),
            "input length {}",
            input.len()
        );
    }

    let hex = decode_runner("Hex::decode_list", "Hex", HEX);
    let mut input = vec![b'0'; 512];
    input.push(b'g');
    invalid(&hex, &input, 512);
    let mut input = vec![b'0'; 4100];
    input.push(b'g');
    invalid(&hex, &input, 4100);
    invalid(&hex, &vec![b'0'; 4103], 4103);

    for (encoding, constructor) in [
        ("standard", "Standard"),
        ("raw_standard", "RawStandard"),
        ("url", "Url"),
        ("raw_url", "RawUrl"),
    ] {
        let call = format!("Base64::decode_list Base64::{constructor}");
        let runner = decode_runner(&call, "Base64", BASE64);
        let padded = !encoding.starts_with("raw_");
        let mut input = vec![b'A'; 256];
        input.push(b'!');
        invalid(&runner, &input, 256);
        let mut input = vec![b'A'; 4096];
        input.push(b'!');
        invalid(&runner, &input, 4096);
        let mut input = vec![b'A'; 4096];
        input.extend_from_slice(b"AB");
        if padded {
            input.extend_from_slice(b"==");
        }
        invalid(&runner, &input, 4097);
        let mut input = vec![b'A'; 4096];
        input.extend_from_slice(b"Zg===");
        invalid(&runner, &input, if padded { 4100 } else { 4098 });
    }
}

fn b64_decode_ref(encoding: &str, data: &[u8]) -> Result<Vec<u8>, i32> {
    let url = encoding.contains("url");
    let padded = !encoding.starts_with("raw_");
    let digits: &[u8] = if url {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
    } else {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    };
    let mut out = Vec::new();
    let mut pending: u32 = 0;
    let mut bits: u32 = 0;
    let mut i = 0usize;
    while i < data.len() {
        let byte = data[i];
        if byte == b'=' {
            if !padded || (bits != 2 && bits != 4) {
                return Err(i as i32);
            }
            break;
        }
        let digit = digits
            .iter()
            .position(|&candidate| candidate == byte)
            .ok_or(i as i32)? as u32;
        pending = (pending << 6) | digit;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((pending >> bits) as u8);
            pending &= (1 << bits) - 1;
        }
        i += 1;
    }
    if bits == 6 {
        return Err(i as i32);
    }
    if pending != 0 {
        return Err(i as i32 - 1);
    }
    if padded {
        let remaining = (4 - i % 4) % 4;
        for _ in 0..remaining {
            if i >= data.len() || data[i] != b'=' {
                return Err(i as i32);
            }
            i += 1;
        }
    }
    if i != data.len() {
        return Err(i as i32);
    }
    Ok(out)
}

fn hex_decode_ref(data: &[u8]) -> Result<Vec<u8>, i32> {
    let mut out = Vec::new();
    let mut high: Option<u8> = None;
    for (index, &byte) in data.iter().enumerate() {
        let digit = match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        };
        let Some(digit) = digit else {
            return Err(index as i32);
        };
        if let Some(first) = high.take() {
            out.push(first * 16 + digit);
        } else {
            high = Some(digit);
        }
    }
    if high.is_some() {
        return Err(data.len() as i32);
    }
    Ok(out)
}

#[test]
fn base64_matches_strict_reference_on_all_tail_digits_and_mutations() {
    const COMMON: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    for (encoding, constructor) in [
        ("standard", "Standard"),
        ("raw_standard", "RawStandard"),
        ("url", "Url"),
        ("raw_url", "RawUrl"),
    ] {
        let call = format!("Base64::decode_list Base64::{constructor}");
        let runner = decode_runner(&call, "Base64", BASE64);
        let padded = !encoding.starts_with("raw_");
        let mut alphabet = COMMON.to_vec();
        alphabet.extend_from_slice(if encoding.contains("url") {
            b"-_"
        } else {
            b"+/"
        });
        let mut checked = 0;
        for tail in &alphabet {
            let mut two = vec![b'A', *tail];
            if padded {
                two.extend_from_slice(b"==");
            }
            let (status, out, _) = runner.run(&two, false);
            assert_eq!(status, 0);
            assert_eq!(
                decode_result(&out),
                b64_decode_ref(encoding, &two),
                "{encoding} {two:?}"
            );
            let mut three = vec![b'A', b'A', *tail];
            if padded {
                three.push(b'=');
            }
            let (status, out, _) = runner.run(&three, false);
            assert_eq!(status, 0);
            assert_eq!(
                decode_result(&out),
                b64_decode_ref(encoding, &three),
                "{encoding} {three:?}"
            );
            checked += 2;
        }
        let seeds: &[&[u8]] = if padded {
            &[b"Zm9v", b"Zm9vYg=="]
        } else {
            &[b"Zm9v", b"Zm9vYg"]
        };
        for seed in seeds {
            for position in [0, 2, 4] {
                if position >= seed.len() {
                    continue;
                }
                for byte in 0..=255u8 {
                    let mut input = seed.to_vec();
                    input[position] = byte;
                    let (status, out, _) = runner.run(&input, false);
                    assert_eq!(status, 0, "{encoding} {input:?}");
                    assert_eq!(
                        decode_result(&out),
                        b64_decode_ref(encoding, &input),
                        "{encoding} {input:?}"
                    );
                    checked += 1;
                }
            }
        }
        eprintln!("codec fixture Base64 {encoding} strict reference cases={checked}");
    }
}

#[test]
fn hex_matches_strict_reference_on_both_symbol_positions() {
    let runner = decode_runner("Hex::decode_list", "Hex", HEX);
    let mut checked = 0;
    for position in [0, 1] {
        for byte in 0..=255u8 {
            let mut input = b"A0".to_vec();
            input[position] = byte;
            let (status, out, _) = runner.run(&input, false);
            assert_eq!(status, 0, "{input:?}");
            assert_eq!(decode_result(&out), hex_decode_ref(&input), "{input:?}");
            checked += 1;
        }
    }
    for input in [
        b"a".as_slice(),
        b"A0B".as_slice(),
        b"0x00".as_slice(),
        b"A0 ".as_slice(),
        b"A0\n".as_slice(),
        b"\xff\xff".as_slice(),
    ] {
        let (status, out, _) = runner.run(input, false);
        assert_eq!(status, 0);
        assert_eq!(decode_result(&out), hex_decode_ref(input), "{input:?}");
        checked += 1;
    }
    let (status, out, _) = runner.run(b"66", true);
    assert_eq!((status, out), (1, vec![0]));
    eprintln!("codec fixture Hex strict reference cases={checked}");
}
