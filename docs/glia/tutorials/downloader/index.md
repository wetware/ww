# Finish the downloader

For the final design exercise, put the decisions from the last two parts together. We'll use a short event trace so you can test the protocol without running a cluster.

## 21. Ask more than one peer

Your manifest is A, B, A, C. Begin with an empty store and a limit of two outstanding requests. Mina can serve A and C. Jo can serve B. Both peers have granted read access.

Request A and B. B arrives first. After verifying B, the downloader has room to request C. Now C arrives. What can you play?

Nothing yet, if playback starts at the beginning. A is still missing. Once it arrives, you can play all four pieces.

**Your turn.** Draw three rows for request order, reply order and playback order. Circle the two positions that use the same verified block. Count pending requests after each event. Even on one Cell, another request may run while the first one is suspended.

## 22. Replay a bad afternoon

Start over with A and C already verified. Both peers now offer B. Trace the following events, recording what the downloader should do next.

| Event | Decision to check |
| --- | --- |
| Ask Mina for B | Mark the request pending. |
| Mina misses the deadline | Try Jo and remember that Mina may still reply. |
| Jo sends corrupt bytes | Discard them. B is still missing. |
| Mina's original reply arrives intact | Accept the verified block once if the transfer is still active. |
| A duplicate arrives | Leave the completed file unchanged. |

**Change the order.** Deliver Mina's good reply before Jo's corrupt one. Can a late failure erase an earlier success? Keep the decision about accepting a block separate from the operations that fetch and store it.

A test can supply the events in a fixed order. A running system gets them from clocks, storage and peers. The same decision function can serve both.

## 23. Find another copy

Until now, someone gave us a list of peers. In a larger network we can use a block identifier to look for possible providers. A listing may be stale. A provider might be reachable and still refuse the request.

**Try three sources.** The first has moved. The second requires a grant you don't hold. The third returns the correct block. Which of those outcomes tells you anything about the bytes?

There's a separate trust question. If someone replaces both the recording and the manifest, checking each block against that new manifest can succeed. How did you get the original manifest from your friend?

Read [Content addressing and routing](https://docs.wetware.run/docs/explanation/content-addressing-and-routing/) for the Wetware side of the lookup.

## 24. Pick up where you left off

The application stops halfway through a transfer. When it starts again, it finds verified A and C on disk. It also finds a partial download of B.

**Plan the restart.** Check the saved blocks against the trusted manifest. Request B again if the partial bytes don't verify. Rebuild A, B, A, C in order. Only publish the completed file once the result is verified.

Now take the last provider of B offline. What should your friend see? A useful answer names the missing piece and preserves the work already done.

## The final test

When the service implementation is ready, try this with a friend. Share a short recording. Start a download from two providers, interrupt one and resume from the other. Compare the recovered bytes with the original.

Then put on your headphones.

[Back to Learn Glia](/docs/tutorials/) · [Explore effects and capabilities](/docs/explanation/)
