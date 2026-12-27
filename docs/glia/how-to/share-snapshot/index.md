# Pass a snapshot to two cells

You want two workers to edit the same take. One will trim the opening. The other will repeat the ending. Both should be able to finish even if you accept the first edit before the second worker starts.

## Choose a version once

Use the [recording from Learn Glia](/docs/tutorials/files/) with playback order A, B, A, C. Collect the sound map and playback vector under one root. If you use a name like *latest*, resolve it once before you send either job.

Send each worker the same root CID and its editing instruction. Give each a reader for the input it needs. A worker that only rearranges labels can do its job without reading the raw audio if you give it the order separately.

## Keep the input available

Keep the original available until both workers have finished reading it or have secured independent copies. If a worker needs storage for its result, arrange that separately. Neither worker needs the right to replace your published selection.

Ask each worker to return the root it started from along with the root it produced. Keep the results available while you compare them.

## Check the replies

| Worker | Input | Expected playback |
| --- | --- | --- |
| Drop the first piece | Original | B A C |
| Repeat the last two pieces | Original | A B A C A C |

Now run the jobs in the opposite order. The same edits should give the same sequences. If the second worker returns B A C A C, it edited the trimmed version. Check where you resolved *latest*.

[Change just one position in the shared vector.](/docs/how-to/shared-vector/) [Why does the sender’s lifetime matter?](/docs/explanation/retention/)
