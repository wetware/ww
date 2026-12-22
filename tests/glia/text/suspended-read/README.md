# #1137 suspended-read cancellation qualification

## Integration and replay

[PR #1187](https://github.com/wetware/ww/pull/1187) merged as `2f8953c827ac3ede39d5909ea1e3b770c5f50cbb`. Its parents are `bc3ec2162178f58263945e1b5c74435290c370a8` and `c26054648ade12a87c2c9a34710ba52cda760b65`. The latter retains fixture commits `543c3c7a6f95b2108fc3418f4ac705d0181d46a0` and `4e6d3f4f6d25cb8588e7adbcb7eed73412f42414`. The merge tree is the exact tree qualified before merge, `cce243312daf5ef71dc6d08d74bae9e6c035298c`. This workspace fast-forwarded to `4b8aafa99c0530da9b733e8e57df8d141dc7c7f8` with no changes to the text fixture files. The [merge push Fast CI](https://github.com/wetware/ww/actions/runs/51012286659) passed, including Glia stages and signed installation and the aggregate Test check. All 11 standalone [text fixtures](merged-fixtures.txt) also passed. Fast CI does not run the local suspension probe.

Run these commands from the repository root on a POSIX host:

```sh
python3 tests/glia/text/suspended-read/probe.py
mkdir -p .context/tmp
rustc --edition 2021 --test -D warnings tests/glia/text/utf8.rs -o .context/tmp/glia-1137-post-merge
.context/tmp/glia-1137-post-merge --nocapture
```

[The seven probe tests](probe.py) passed on macOS 27.2.1 with Python 3.15.3. [The transcript](probe-output.txt) includes subcases. A nonblocking OS pipe supplies actual bytes, would-block on an empty open pipe, and EOF after the caller closes its write endpoint. The fixture controls dispatch, the syscall, acknowledgement and cleanup in a deterministic schedule. The fixture injects reset and suppresses progress evidence for the uncertain cases. Two tests also cancel actual asyncio tasks. One parks on pipe readiness before the only read call. The other parks after the syscall and before delivery, with the result recorded in owner staging. Each independently observes the cleanup event from the task. The deterministic state-machine cases control cleanup as a separate event. P3 cancellation acknowledgement and physical Cell cleanup remain outside the probe.

## What an alias can observe

| Observed barrier outcome | Result and ownership |
| --- | --- |
| Cancel with confirmed zero | The pipe returned would-block with no bytes. Cleanup alone left the alias busy. With both observations settled, the next alias resumed at byte 2 with UTF-8 carry `E2`, completed `a€`, and delivered the record once. The caller-owned pipe stayed open. |
| Cancel with confirmed bytes | The provider read `LF z LF` at `[3,6)` while a full `ab` payload held CR at byte 2. Transfer acknowledgement alone left the alias busy. Cleanup released the reservation and staged bytes moved to the shared view. The alias returned `ab` with CRLF at cursor 4 and kept `z LF` buffered. The other alias consumed that buffer before another source request. Reset remained a typed failure at byte 6. |
| Completion wins | Settled completion recorded one outcome. A later cancellation for that ticket returned stale. Duplicate acknowledgements and completions from a prior ticket left the cursor and outputs unchanged. |
| Cancel with uncertain progress | Both aliases remained unavailable after cleanup, with unchanged confirmed cursor, UTF-8 carry, pending CR, or partial payload. Neither dispatched a retry. The hidden transfer consumed either zero or one byte. After retirement, a separate caller probe read `xy` in the first case and `y` in the second. The caller's pipe survived both. There was no basis for the view to select a safe resume position. |

The retained view owns the physical bytes returned into staging after confirmed transfer. The decoder owns the consumption position within those bytes. Cancellation ends active demand and preserves confirmed progress. This fixture requires both a correlated transfer outcome and independent cleanup before new demand can reuse the reader. A completion that also proves staging release could satisfy both conditions. Cleanup by itself establishes no transfer count. Settlement is the fixture’s linearization point for a completed demand. A cancellation delivered before settlement can end the demand even when the provider has transferred bytes. Confirmed-byte accounting and record delivery are separate events. The fixture preserves that distinction even when a read completes after the requesting alias has cancelled.

## Record behavior after interruption

After a cancelled read supplies known lookahead at a full payload, the returning alias observes the same scalar-first outcome as the merged record fixture:

- `ab CR é z` consumes `é`, reports oversize at CR byte 2, and leaves `z` unread at cursor 5.
- `ab CR E2 ! z` consumes the offending byte, reports malformed at byte 3, and leaves `z` unread at cursor 5.
- `ab CR EOF` makes CR payload and reports oversize at byte 2 with cursor 3. `ab CR E2 EOF` reports truncation at `3..4`. Replacing EOF with a reset reports the original upstream cause at byte 4.
- Logical lines returned `ab` and `z`. Lossless records returned spans `0..4` and `4..6` and kept CRLF and LF. Reassembling the lossless output reproduced `ab CR LF z LF`. Both projections advanced the same cursor and exposed the same typed terminal result.

The fixture latches each failure without draining. It retains unread bytes but does not expose them through the failed view. A consumed scalar or offending byte is already past the decoder cursor. The fixture defines no rewind, raw handoff, or public recovery policy. Partial state and the caller's ownership are distinct. Keeping the caller's handle alive does not restore consumed bytes or transfer a view's buffered suffix back to that handle.

## Provider evidence and decisions for review

The [current command adapter](https://github.com/wetware/ww/blob/4b8aafa99c0530da9b733e8e57df8d141dc7c7f8/glia/driver/src/stdin.wat) returns byte counts for completed reads, including a final count with stream drop. It returns buffered bytes before checking terminal completion. Its finish path drops the reader and completion handles. The [builder](https://github.com/wetware/ww/blob/4b8aafa99c0530da9b733e8e57df8d141dc7c7f8/glia/driver/src/builder.rs#L100) wires canonical stream read and drop, with no transfer-level cancellation operation on the Glia command surface. The [blocked Cell fixture](https://github.com/wetware/ww/blob/4b8aafa99c0530da9b733e8e57df8d141dc7c7f8/tests/glia/stdin/controls.rs#L121) drops the run, awaits filesystem cleanup separately and observes pipe closure. These paths do not expose a retained-reader transfer count when the Cell is cancelled. The pipe-backed probe neither runs nor qualifies those paths. Generated Glia, session reuse with a real provider and integrated memory bounds remain open. The embedding search timed out. The review used the accepted [#1136 decision](https://github.com/wetware/ww/issues/1136#issuecomment-7856163302) and pinned code.

Recommend agreeing on LF/CRLF, bare CR payload, final nonempty record at clean EOF, and separate logical and lossless projections. Recommend preserving typed source and decoding failures during scalar-first CR lookahead. Byte-first framing could report oversize one scalar earlier. It can also hide a reset after the first byte of a multibyte lookahead. Revisit the ordering if a selected consumer needs byte-first fault precedence.

Recommend allowing alias resumption only after independently observed safe settlement and exact accounting. If the selected P3 provider cannot establish how far it advanced, hold the view unavailable for explicit disposition. To qualify real resumption, require a transfer-level acknowledgement correlated with the read reservation, a proof that no late completion can write staging, and equal command and persistent-shell traces across aliases. Keep resynchronization, raw handoff, numeric limits, diagnostic representation, public names and signatures provisional. Preserve the ratified versioned Unicode `White_Space` default, explicit ASCII splitting, and the five-byte ASCII `wc` control. B.3 remains parked.
