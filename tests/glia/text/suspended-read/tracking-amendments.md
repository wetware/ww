# Exact tracking amendments

For review only. Each proposed action adds one comment at the linked destination.

## [wetware/ww#1137](https://github.com/wetware/ww/issues/1137)

### Exact comment

[PR #1187](https://github.com/wetware/ww/pull/1187) merged as `2f8953c8` with both reviewed fixture commits and the documentation commit preserved. [Merge push Fast CI](https://github.com/wetware/ww/actions/runs/51012286659) passed. All 11 standalone text tests passed on the synchronized integration tree.

Seven pipe-backed cancellation tests exercised two aliases and independent cleanup. Two tests cancelled actual asynchronous tasks before a syscall and after a syscall but before delivery. Confirmed zero resumed at the original cursor with UTF-8 carry intact. Confirmed bytes became shared input after cleanup and completed a pending CRLF without replay. With unknown transfer progress, both aliases refused new demand after cleanup. The caller-owned pipe stayed open, but a hidden transfer changed its surviving suffix. The current Cell cancellation evidence establishes teardown and pipe closure. Live P3 alias resumption still requires correlated transfer and cleanup evidence.

Recommend preserving scalar-first typed failure precedence, LF and CRLF, bare CR payload and a final nonempty record at clean EOF. Keep logical lines separate from lossless records. Public names, signatures, numeric limits, recovery and suffix handoff remain provisional. Preserve ratified versioned Unicode `White_Space`, explicit ASCII splitting and the five-byte ASCII `wc` control. B.3 remains parked.

## [wetware/ww#1136](https://github.com/wetware/ww/issues/1136)

### Exact comment

The independent #1137 probe exercised the accepted one-reader ownership model with two aliases. While a refill was unsettled, the second alias observed busy even after cancellation. Independent cleanup alone did not establish transfer progress. Correlated confirmed-zero or exact-byte evidence plus cleanup allowed resumption. Unknown progress blocked both aliases without another read. Previously confirmed input and the caller-owned pipe survived retirement of the view.

The probe used a real POSIX pipe with a controlled owner schedule. Real P3 retained-session cancellation remains unqualified. A follow-up should require provider evidence for the transfer range and staging release before enabling reuse. Keep explicit disposition of uncertain reads and public recovery policy open.
