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
interface HttpClient @0xffe2126403bda6eb {
  get @0 (url :Text, headers :List(Header)) -> (status :UInt16, headers :List(Header), body :ResponseBody);
  post @1 (url :Text, headers :List(Header), body :Data) -> (status :UInt16, headers :List(Header), body :ResponseBody);
}

interface ResponseBody {
  # Request 1 to 65536 bytes. Larger requests are clamped. Empty data means
  # EOF. Upstream and limit failures reject the read. Issue one read at a time.
  read @0 (maxBytes :UInt32) -> (data :Data);
  # End consumption and release the upstream response. Idempotent.
  close @1 ();
}
