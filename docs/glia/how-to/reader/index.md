# Share a reader

Your downloader has access to a block store. Give a helper enough access to check for a piece without letting it replace one.

1. Choose a reference that exposes only the read operation on the intended store. If the reference exposes writes too, obtain a narrower one from the provider before sharing it.
2. Pass the reader to the helper. Keep administration and write references with their owner.
3. Check what happens when the block is present, absent and inaccessible. Record these outcomes separately.

Try the [block-store simulation](/#grants). Select each grant before pressing **Fetch block**.

| Grant | What to check |
| --- | --- |
| No grant | The downloader sends no request. |
| Read A | The downloader receives a block from A. |
| Read B | The downloader asks B. B has no copy. |

Now try **Try to write**. Neither reader exposes that operation. A missing block and a missing permission lead to different fixes. [Diagnose a missing grant](/docs/reference/diagnostics/#missing-permissions).
