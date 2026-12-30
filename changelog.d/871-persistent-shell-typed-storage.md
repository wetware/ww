- Store typed scalar roots and composite scalar fields in the private shell
  helper with raw u64 payload bits, independent logical numeric kind and
  validity, preserving raw values across aliases, fields and projections while
  legacy i32 readers reject mismatched, invalid or out-of-width kinds. Decode remains through
  the shared compiler numeric storage contract; no new execution admission is
  activated.
