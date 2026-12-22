# When the sender exits

Your editor sends a recording to a player and quits. The player opens the recording, plays the rain and falls silent just before the bell.

It has the right CID. It even played the first sound. What went wrong?

## Three different questions

| Question | What answers it |
| --- | --- |
| Which take did you send? | The root CID identifies the version. |
| Where may the player ask for it? | A read capability lets the player use a particular store. |
| Who will keep it available? | A holder agrees to retain the data for as long as it’s needed. |

The player already had the rain in its cache. The editor held the only copy of the bell. If that copy disappears, the link still describes exactly which bytes the player needs.

## The gap between send and receive

Imagine the editor puts the root in a message and immediately releases its last claim on the recording. The player is still waiting for its turn to run. During that gap, storage could reclaim the very blocks the message refers to.

A handoff needs continuous protection. One way to arrange it is for the sender to keep its copy until the recipient confirms it has secured its own. A message saying “I received the CID” is too early. Ask what the recipient will still be able to read when the sender leaves.

## A copy on another machine

A store can keep every block and still be unreachable from a train in a tunnel. If the goal is offline playback, the player needs a local copy of the audio too. If the goal is just to rearrange the track list, a local copy of the order may be enough.

That distinction also tells you what to test. Start a fresh player with the original provider disconnected. Seek straight to the bell. A successful replay from a warm editor session would have told you much less.

[Prepare a recording for offline use.](/docs/how-to/materialize/)
