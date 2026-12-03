# Outbound HTTP capability for WASM guests.
#
# Domain-scoped: the host-side proxy checks the URL host against an
# allowlist before making the request. Epoch-guarded.

@0xc8e3b0a1d2f4e567;

struct Header {
  name @0 :Text;
  value @1 :Text;
}

# Streaming contract. A new interface ID makes legacy buffered clients fail
# dispatch before the Host sends their request.
interface HttpClient @0x9dcdf83afec9cf6e {
  get @0 (url :Text, headers :List(Header)) -> (status :UInt16, headers :List(Header), body :ResponseBody);
  post @1 (url :Text, headers :List(Header), body :RequestBody) -> (status :UInt16, headers :List(Header), body :ResponseBody);
}

interface ResponseBody {
  # Request 1 to 65536 bytes. Larger requests are clamped. Empty data means
  # EOF. Upstream and limit failures reject the read. Issue one read at a time.
  read @0 (maxBytes :UInt32) -> (data :Data);
  # End consumption and release the upstream response. Idempotent.
  close @1 ();
}

# Guest-supplied, one-shot POST body. The Host issues one read at a time.
interface RequestBody {
  # Return at most maxBytes. Empty data ends the upload. A failed read
  # aborts the HTTP request. The Host drops the capability on teardown.
  read @0 (maxBytes :UInt32) -> (data :Data);
}
