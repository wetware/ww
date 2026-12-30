// Replay the Rust vectors with Go's independent encoding/binary implementation.
package main

import (
	"bufio"
	"bytes"
	"encoding/binary"
	"encoding/hex"
	"fmt"
	"math"
	"os"
	"strconv"
	"strings"
)

func require(ok bool) {
	if !ok {
		panic("vector mismatch")
	}
}

// Check the entire initialized region before writing. Spare capacity is
// unavailable to overwrite, even when the backing array could hold the data.
func overwrite(dst []byte, offset int, data []byte) bool {
	if offset < 0 || offset > len(dst) || len(data) > len(dst)-offset {
		return false
	}
	copy(dst[offset:], data)
	return true
}

func checkWrites(wire, appended []byte) {
	require(appended[0] == 0x55 && bytes.Equal(appended[1:], wire))
	dst := make([]byte, len(appended), len(appended)+16)
	dst[0] = 0x55
	require(overwrite(dst, 1, wire) && bytes.Equal(dst, appended))
	for _, at := range []int{-1, 2, len(dst), math.MaxInt} {
		require(!overwrite(dst, at, wire) && bytes.Equal(dst, appended))
	}
}

func checkFixed[T comparable](order binary.ByteOrder, wire []byte, value T) {
	appended, err := binary.Append([]byte{0x55}, order, value)
	require(err == nil)
	checkWrites(wire, appended)
	var got T
	for i := range wire {
		_, err := binary.Decode(wire[:i], order, &got)
		require(err != nil)
	}
	input := append(wire, 0xff, 0)
	n, err := binary.Decode(input, order, &got)
	require(err == nil && bytes.Equal(input[n:], []byte{0xff, 0}))
	// Compare bits for floats. NaNs never compare equal, and -0 == 0.
	switch v := any(got).(type) {
	case float32:
		require(math.Float32bits(v) == math.Float32bits(any(value).(float32)))
	case float64:
		require(math.Float64bits(v) == math.Float64bits(any(value).(float64)))
	default:
		require(got == value)
	}
}

func checkVarint(ty string, wire []byte, bits uint64) {
	input := append(wire, 0xff, 0)
	var n int
	if ty == "u32" || ty == "u64" {
		checkWrites(wire, binary.AppendUvarint([]byte{0x55}, bits))
		var got uint64
		got, n = binary.Uvarint(input)
		require(got == bits)
	} else {
		require(ty == "i32" || ty == "i64")
		x := int64(bits)
		if ty == "i32" {
			x = int64(int32(bits))
		}
		checkWrites(wire, binary.AppendVarint([]byte{0x55}, x))
		var got int64
		got, n = binary.Varint(input)
		require(got == x)
	}
	require(n == len(wire) && bytes.Equal(input[n:], []byte{0xff, 0}))
}

func checkFailure(ty string, wire []byte, failure string) {
	x, n := binary.Uvarint(wire)
	_, signedN := binary.Varint(wire)
	require(n == signedN)
	maxGroups := binary.MaxVarintLen64
	if ty == "u32" || ty == "i32" {
		maxGroups = binary.MaxVarintLen32
	} else {
		require(ty == "u64" || ty == "i64")
	}
	switch failure {
	case "UnexpectedEnd":
		require(n == 0 && len(wire) < maxGroups)
	case "NonCanonical":
		// Go accepts redundant groups. Re-encoding removes them.
		require(n == len(wire) && n <= maxGroups && len(binary.AppendUvarint(nil, x)) < n)
	case "Overflow":
		switch {
		case wire[len(wire)-1] >= 128:
			// A continuation at the width limit cannot be completed
			// legally, but Go reports incomplete input.
			require(n == 0 && len(wire) == maxGroups)
		case ty == "i32" || ty == "u32":
			// Go only decodes 64-bit values. It accepts both excess
			// payload bits and a sixth, redundant group here.
			require(n == len(wire) && (x > math.MaxUint32 || n > binary.MaxVarintLen32))
		default:
			require(n < 0)
		}
	default:
		panic(failure)
	}
}

func check(line string) {
	fields := strings.Split(line, "\t")
	require(len(fields) == 4)
	codec, ty, result := fields[0], fields[1], fields[2]
	var wire []byte
	var err error
	if fields[3] == "-" {
		wire = []byte{}
	} else {
		wire, err = hex.DecodeString(fields[3])
		require(err == nil)
	}
	bits, err := strconv.ParseUint(result, 16, 64)
	if err != nil {
		require(codec == "Varint")
		checkFailure(ty, wire, result)
		return
	}
	limit := ^uint64(0)
	switch ty {
	case "u8":
		limit = 0xff
	case "u32", "i32", "f32":
		limit = 0xffffffff
	case "u64", "i64", "f64":
	default:
		panic(ty)
	}
	require(codec == "Varint" || codec == "BigEndian" || codec == "LittleEndian")
	require(bits <= limit)
	if codec == "Varint" {
		checkVarint(ty, wire, bits)
		return
	}
	var order binary.ByteOrder = binary.BigEndian
	if codec == "LittleEndian" {
		order = binary.LittleEndian
	} else {
		require(codec == "BigEndian")
	}
	switch ty {
	case "u8":
		checkFixed(order, wire, uint8(bits))
	case "u32":
		checkFixed(order, wire, uint32(bits))
	case "i32":
		checkFixed(order, wire, int32(bits))
	case "u64":
		checkFixed(order, wire, bits)
	case "i64":
		checkFixed(order, wire, int64(bits))
	case "f32":
		checkFixed(order, wire, math.Float32frombits(uint32(bits)))
	case "f64":
		checkFixed(order, wire, math.Float64frombits(bits))
	default:
		panic(ty)
	}
}

func main() {
	scanner := bufio.NewScanner(os.Stdin)
	count := 0
	defer func() {
		if failure := recover(); failure != nil {
			fmt.Fprintf(os.Stderr, "line %d: %s\n", count, scanner.Text())
			panic(failure)
		}
	}()
	for scanner.Scan() {
		count++
		check(scanner.Text())
	}
	if err := scanner.Err(); err != nil {
		panic(err)
	}
	require(count == 1972)
	fmt.Printf("%d binary vectors passed\n", count)
}
