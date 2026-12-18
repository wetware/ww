# Put a file back together

Let's build the part of the downloader that can work offline. We'll trace the data by hand while the collection and file APIs take shape. All you need is a pencil.

## 11. The missing middle

Your friend gives you a manifest, an ordered list of the pieces that make up the recording. Each piece is a **block**. For this exercise, the letters A, B and C stand for the expected content identifiers of three blocks.

```
Manifest     A  B  C
Local store  C  A
```

The store has no playback order. The manifest does. Walk the manifest from left to right and look up each identifier in the store.

**Your turn.** Draw a box for each position. Give each box one of two labels, present or missing. Which box needs attention? Now suppose B exists and contains zero bytes. Does that make it missing? Remember the [zero byte](/docs/tutorials/commands/) from the previous part.

These labels are the beginning of a data type. Pattern matching lets a program choose what to do for each case. A present block carries data. A missing one carries the identifier we still need.

## 12. Follow the list

Try a recording with a repeated sound.

```
Manifest     A  B  A  C
Local store  A  C
```

Start with the simplest possible file. An empty manifest needs no blocks. For a longer manifest, check the first entry and repeat the same procedure on the remaining entries. Each step leaves a shorter list. That's recursion with a clear stopping point.

You can also describe the work as a sequence of collection operations. Map each identifier to a lookup result. Filter for missing results. Fold the results into a set of requests.

**Your turn.** Add B to the store. How many different blocks must you keep? How many pieces should you play? Three stored blocks produce four pieces of audio. Removing duplicates from the manifest would change the recording.

## 13. Can we trust this piece?

Imagine that each block contains just one byte. Here are the bytes you expect, written in hex.

| Block | Expected bytes | Received bytes |
| --- | --- | --- |
| A | 08 | 08 |
| B | 10 | 11 |
| C | 20 | 20 |

The sizes all match. One byte is still wrong. With a real recording, you can calculate the content identifier of the received bytes and compare it with the identifier in a trusted manifest.

Pass the expected identifier and received bytes to a pure check. Give the caller the job of finding the bytes. A helper can remember the expected identifier for later comparisons. A function that carries values from its surroundings is called a **closure**.

**Your turn.** Reject the bad block. Can you do that with the network disconnected? If a helper quietly starts fetching replacement bytes, which part of the design should change?

## 14. A file may be incomplete

A missing block, a corrupt reply and an unreadable local file all interrupt playback. They call for different responses.

- A missing block gives us something to request.
- A corrupt reply gives us bytes to discard and a reason to try another source.
- A read failure tells us the local store couldn't answer. It might still contain the block.

Keeping those possibilities distinct lets a caller decide how to recover. Include the block identifier and position in the failure so the caller can explain what happened.

**Your turn.** Suppose a read stops early. What information tells you whether the last block was naturally short or incomplete? Check the bytes against the expected identity before accepting them.

## 15. Make a local copy

Replace the bad B with the correct byte. Restore the manifest from chapter 12. Write the bytes in order before looking at the answer.

```
08 10 08 20
```

You've just reconstructed a file from an unordered store. For a real file, process bounded chunks so the whole recording needn't fit in memory. Keep the manifest reader, block validator and output writer separate. Check size calculations before allocating space.

**Test your design.** Repeat with an empty manifest, a single block and a short final block. Compare exact output bytes with the original. Keep any partial output separate until every block verifies.

[Next · Ask a peer →](/docs/tutorials/peers/)
