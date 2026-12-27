# Sharing data across cells

You finish editing a field recording and send it to two friends. One cuts the introduction. The other turns the last few seconds into a loop.

Which version do you have now?

**The one you sent.** All three of you can keep working. Nobody has to take a lock, and nobody has to make three complete copies of the recording before the first edit.

## A map for names, a vector for order

Give each editor a cell. In [Learn Glia](/docs/tutorials/files/#11-the-missing-middle), the recording plays four pieces in order. The first sound occurs twice. Here’s one way to describe the same recording with two shared collections.

| Shared collection | Contents | Question |
| --- | --- | --- |
| Map | A → rain, B → bell, C → wind | Which sound does this name refer to? |
| Vector | A, B, A, C | Which sound plays here? |

In the map, “rain” stands for a link to the audio. The vector holds the names. This small choice makes two quite different edits possible.

Change the map entry for A and you hear the new rain **both times**. Change the third position in the vector to B and you hear a second bell. The opening rain stays exactly as it was.

Compare [reading a name from the map](/docs/how-to/shared-map/) with [editing one position in the vector](/docs/how-to/shared-vector/).

## What crosses the boundary?

A cell has its own memory. An address inside the editor would be useless to a player on another machine. Instead, the editor can describe the recording in IPLD, a way to represent data with links to other data. Each link identifies its target by content.

Imagine a small document with two links, one to the map and one to the vector. The content identifier, or CID, of that document identifies a particular pairing of sounds and playback order. Give both cells that root CID and they can agree on the exact take under discussion.

The player can follow links as it needs them. It may already have the rain. It may need to fetch the bell. The editor can go on to produce a new cut while the player is still reading the old one.

## What changes with an edit?

| Version | Playback | Sound map |
| --- | --- | --- |
| Original | A B A C | Original |
| Trimmed | B A C | Original |
| Loop | A B A C A C | Original |

Each cut has its own root. All three can link to the very same map and audio. Even parts of a large collection can be reused between versions. That reuse is called *structural sharing*.

There’s no rule here that says which cut wins. To choose a release, agree on a root and publish that choice. To keep comparing edits, keep their roots available.

## What stays in the cell?

A map can hold the CID of a sound. The player’s open output stream, its running decoder and its permission to read a private store belong to the running program. Following a link to the map doesn’t give another cell any of those things.

[Pass a snapshot to two cells](/docs/how-to/share-snapshot/) to try the two edits. If the editor needs to quit before the workers finish, see [When the sender exits](/docs/explanation/retention/).

*Library design.* The shared map and vector illustrate the proposed IPLD-backed standard library. The [operation guide](/docs/reference/api/#shared-collections) describes which reads can fail.
