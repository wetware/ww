# Edit one position in a shared vector

You want the recording to open with rain as before, but play a bell the second time the rain comes in. Both rain sounds use the name A. Editing the entry for A in the sound map would change them both.

## Choose the position

Start with the original playback vector. Count from zero.

| Position | 0 | 1 | 2 | 3 |
| --- | --- | --- | --- | --- |
| Original | A | B | A | C |
| New take | A | B | **B** | C |

Read position 2 from the version you intend to edit. Check that it holds A and that B exists in the sound map. If you can’t resolve the required data, stop before publishing a replacement.

## Describe the edit

**Library sketch.** Let your editor supply a function called `replace`. Give it a position, a new value and the vector to edit. You can describe the cut without giving this function the sound map or a player.

```
let second_bell replace order =
  order | replace 2 "B"
```

The position belongs to the original cut. If a friend trims the first piece, the same position now holds C. Send the edit with the root it was made against.

## Keep both cuts

Create a new vector with B at position 2. Pair it with the original sound map. Keep both roots so the player can switch between takes. Neither cut needs a new recording of the bell.

Using the [one-byte sounds](/docs/tutorials/files/#15-make-a-local-copy) from the course, check the two outputs.

| Take | Bytes in playback order |
| --- | --- |
| Original | `08 10 08 20` |
| Edited | `08 10 10 20` |

If you hear the bell at the start too, check whether you replaced the sound named A or changed every occurrence of A. If you hear only one bell, check whether your downloader removed duplicates from the playback order. It can fetch the bell once and still play it twice.
