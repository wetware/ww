"""Executable reference vectors for Hex and Base64, independent of Glia.

Run with python3 tests/glia/codecs/text/test_text.py. Offsets in this probe
count UTF-8 bytes from zero. Point at the invalid byte, the end of input for
missing bytes, or the last data digit for nonzero unused bits. These are
fixture conventions pending agreement on the public failure interface.
"""

import base64
import binascii
import random
import unittest


HEX = b"0123456789abcdef"
COMMON = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"
STANDARD = COMMON + b"+/"
URL = COMMON + b"-_"
# Alphabet, required padding for partial groups.
ENCODINGS = {
    "standard": (STANDARD, True),
    "raw_standard": (STANDARD, False),
    "url": (URL, True),
    "raw_url": (URL, False),
}


class Malformed(ValueError):
    def __init__(self, offset):
        super().__init__(offset)
        self.offset = offset


def octets(source):
    return source.encode("utf-8") if isinstance(source, str) else source


def hex_encode(data, upper=False):
    digits = HEX.upper() if upper else HEX
    out = bytearray()
    for byte in data:
        out.append(digits[byte >> 4])
        out.append(digits[byte & 15])
    return out.decode("ascii")


def hex_decode(source):
    data = octets(source)
    out = bytearray()
    for i, byte in enumerate(data):
        if 65 <= byte <= 70:
            byte += 32
        digit = HEX.find(byte)
        if digit < 0:
            raise Malformed(i)
        if i % 2:
            out.append(high | digit)
        else:
            high = digit << 4
    if len(data) % 2:
        raise Malformed(len(data))
    return bytes(out)


def b64_encode(encoding, data):
    digits, padded = ENCODINGS[encoding]
    out = bytearray()
    bits = pending = 0
    for byte in data:
        pending = (pending << 8) | byte
        bits += 8
        while bits >= 6:
            bits -= 6
            out.append(digits[pending >> bits])
            pending &= (1 << bits) - 1
    if bits:
        out.append(digits[pending << (6 - bits)])
        if padded:
            out.extend(b"=" * (-len(out) % 4))
    return out.decode("ascii")


def b64_decode(encoding, source):
    digits, padded = ENCODINGS[encoding]
    data = octets(source)
    out = bytearray()
    bits = pending = 0
    for i, byte in enumerate(data):
        if byte == 61:  # '='
            if not padded or bits not in (2, 4):
                raise Malformed(i)
            break
        digit = digits.find(byte)
        if digit < 0:
            raise Malformed(i)
        pending = (pending << 6) | digit
        bits += 6
        if bits >= 8:
            bits -= 8
            out.append(pending >> bits)
            pending &= (1 << bits) - 1
    else:
        i = len(data)

    if bits == 6:
        raise Malformed(i)
    if pending:
        raise Malformed(i - 1)
    if padded:
        for _ in range(-i % 4):
            if i == len(data) or data[i] != 61:
                raise Malformed(i)
            i += 1
    if i != len(data):
        raise Malformed(i)
    return bytes(out)


def payloads():
    yield from (b"", b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar", b"\xfb\xff")
    for byte in range(256):
        yield bytes([byte])
    yield bytes(range(256))
    yield bytes(range(256)) * 256 + b"\x00\xff"
    rng = random.Random(20261231)
    for length in (0, 1, 2, 3, 4, 5, 7, 8, 15, 16, 31, 32, 63, 64, 255, 256, 1023, 4096):
        yield bytes(rng.randrange(256) for _ in range(length))


def invalid_base64(encoding):
    digits, padded = ENCODINGS[encoding]
    yield from ((b"A", 1), (b"====", 0), (b"A===", 1), (b"AAAA=", 4))
    if padded:
        yield from ((b"Zg===", 4), (b"Zg==AA==", 4), (b"Zg=A", 3))
        yield from ((b"Zg=", 3), (b"Zg", 2), (b"Zm8", 3))
    else:
        yield from ((b"Zg==", 2), (b"Zm8=", 3))
    for byte in b" \t\r\n\v\f\x00\xff" + (b"+/" if digits == URL else b"-_"):
        yield b"AAAAA" + bytes([byte]) + b"AA", 5
    yield "AAAAé".encode(), 4
    # Exhaust both possible partial groups and every noncanonical last digit.
    for prefix, mask in ((b"A", 15), (b"AA", 3)):
        for value, digit in enumerate(digits):
            if value & mask:
                tail = b"=" * (3 - len(prefix)) if padded else b""
                yield prefix + bytes([digit]) + tail, len(prefix)


def canonical_decode(digits, padded, data):
    # Re-encode because strict Python decoding alone can accept mixed
    # alphabets, extra padding or nonzero unused bits.
    standard = data.translate(bytes.maketrans(digits, STANDARD))
    try:
        raw = base64.b64decode(standard + b"=" * (-len(data) % 4), validate=True)
    except binascii.Error:
        return None
    canonical = base64.b64encode(raw, altchars=digits[-2:])
    if not padded:
        canonical = canonical.rstrip(b"=")
    return raw if canonical == data else None


class TextVectors(unittest.TestCase):
    def rejects(self, decode, data, offset):
        with self.assertRaises(Malformed, msg=data) as error:
            decode(data)
        self.assertEqual(error.exception.offset, offset, data)
        if isinstance(data, bytes) and data.isascii():
            self.rejects(decode, data.decode("ascii"), offset)

    def test_hex(self):
        for data in payloads():
            for upper in (False, True):
                encoded = hex_encode(data, upper)
                self.assertEqual(encoded, data.hex().upper() if upper else data.hex())
                self.assertEqual(hex_decode(encoded), data)
                self.assertEqual(hex_decode(encoded.encode()), data)
        self.assertEqual(hex_decode("aBcD"), b"\xab\xcd")
        for data, offset in ((b"0", 1), (b"abc", 3), (b"0xff", 1), (b"0Xff", 1),
                             (b"ff 0", 2), (b"ff\r\n", 2), (b"00\xff", 2)):
            self.rejects(hex_decode, data, offset)
        for byte in range(256):
            data = bytes([byte, 48])
            if byte in HEX + HEX.upper():
                self.assertEqual(hex_decode(data), binascii.unhexlify(data))
            else:
                self.rejects(hex_decode, data, 0)

    def test_base64(self):
        for encoding, (digits, padded) in ENCODINGS.items():
            for data in payloads():
                expected = base64.b64encode(data, altchars=digits[-2:])
                if not padded:
                    expected = expected.rstrip(b"=")
                self.assertEqual(b64_encode(encoding, data), expected.decode())
                self.assertEqual(b64_decode(encoding, expected), data)
                self.assertEqual(b64_decode(encoding, expected.decode()), data)
                self.assertEqual(canonical_decode(digits, padded, expected), data)

    def test_rfc4648_golden(self):
        # Independent fixed vectors from RFC 4648 section 10.
        for data, lower, upper in (
            (b"", "", ""),
            (b"\x00", "00", "00"),
            (b"\xde\xad\xbe\xef", "deadbeef", "DEADBEEF"),
            (b"hello", "68656c6c6f", "68656C6C6F"),
            (b"\xff", "ff", "FF"),
        ):
            self.assertEqual(hex_encode(data), lower)
            self.assertEqual(hex_encode(data, upper=True), upper)
            self.assertEqual(hex_decode(lower), data)
            self.assertEqual(hex_decode(upper), data)
        self.assertEqual(hex_decode("DeAdBeEf"), b"\xde\xad\xbe\xef")
        expected = {
            b"": ("", ""),
            b"f": ("Zg==", "Zg"),
            b"fo": ("Zm8=", "Zm8"),
            b"foo": ("Zm9v", "Zm9v"),
            b"foob": ("Zm9vYg==", "Zm9vYg"),
            b"fooba": ("Zm9vYmE=", "Zm9vYmE"),
            b"foobar": ("Zm9vYmFy", "Zm9vYmFy"),
            b"\xfb\xff": ("+/8=", "+/8"),
        }
        for data, (padded, raw) in expected.items():
            url_padded = padded.replace("+", "-").replace("/", "_")
            url_raw = raw.replace("+", "-").replace("/", "_")
            for encoding, text in (
                ("standard", padded),
                ("raw_standard", raw),
                ("url", url_padded),
                ("raw_url", url_raw),
            ):
                self.assertEqual(b64_encode(encoding, data), text)
                self.assertEqual(b64_decode(encoding, text), data)
        for encoding, data, offset in (
            ("standard", b"-_8=", 0),
            ("url", b"+/8=", 0),
            ("standard", b"Zg==\n", 4),
            ("raw_standard", b"Zg==\n", 2),
        ):
            with self.assertRaises(Malformed, msg=(encoding, data)) as error:
                b64_decode(encoding, data)
            self.assertEqual(error.exception.offset, offset)

    def test_bad_base64_offsets(self):
        for encoding in ENCODINGS:
            def decode(data):
                return b64_decode(encoding, data)

            for data, offset in invalid_base64(encoding):
                self.rejects(decode, data, offset)
            self.rejects(decode, "AAAAé", 4)
            digits, padded = ENCODINGS[encoding]
            seeds = (b"Zm9v", b"Zm9vYg==" if padded else b"Zm9vYg")
            for seed in seeds:
                for position in range(len(seed)):
                    for byte in range(256):
                        data = seed[:position] + bytes([byte]) + seed[position + 1:]
                        raw = canonical_decode(digits, padded, data)
                        if raw is not None:
                            self.assertEqual(decode(data), raw)
                        else:
                            with self.assertRaises(Malformed, msg=(encoding, data)) as error:
                                decode(data)
                            if byte != 61 and byte not in digits:
                                self.assertEqual(error.exception.offset, position, (encoding, data))

    def test_bad_hex_all_positions(self):
        valid = HEX + HEX.upper()
        for position in (0, 1):
            for byte in range(256):
                data = bytearray(b"A0")
                data[position] = byte
                data = bytes(data)
                if byte in valid:
                    self.assertEqual(hex_decode(data), bytes([int(data.decode(), 16)]))
                else:
                    with self.assertRaises(Malformed, msg=(position, byte)) as error:
                        hex_decode(data)
                    self.assertEqual(error.exception.offset, position)
        for data, offset in ((b"A0B", 3), (b"0x00", 1), (b"A0 ", 2), (b"A0\n", 2)):
            with self.assertRaises(Malformed, msg=data) as error:
                hex_decode(data)
            self.assertEqual(error.exception.offset, offset)

    def test_single_byte_mutations(self):
        for encoding, (digits, padded) in ENCODINGS.items():
            for seed in (b"Zg==", b"Zm8=", b"Zm9v"):
                if not padded:
                    seed = seed.rstrip(b"=")
                for i in range(len(seed)):
                    for byte in range(256):
                        data = seed[:i] + bytes([byte]) + seed[i + 1:]
                        raw = canonical_decode(digits, padded, data)
                        if raw is None:
                            with self.assertRaises(Malformed, msg=(encoding, data)):
                                b64_decode(encoding, data)
                        else:
                            self.assertEqual(b64_decode(encoding, data), raw)


if __name__ == "__main__":
    unittest.main()
