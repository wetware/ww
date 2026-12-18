# Ask a peer

We have the beginning and the end. The middle is still missing. Let's decide how to find it.

These are design exercises for a distributed program. The worker and permission exercises link to simulations. Writing and running the peer service itself will need Glia's service support.

## 16. Who should we ask?

Two peers, Mina and Jo, say they have block B. We have permission to ask Mina. No request is in flight.

Write down one proposed action. Now imagine the caller has sent that request and recorded it as pending. What should the next decision be?

A simple policy asks Mina once, then waits for a reply or deadline. Give the decision function the missing identifiers, possible sources, grants and pending requests as data. It returns an action for another part of the program to carry out.

**Try it.** Give the function the same starting state twice. You should get the same proposal twice, with no messages sent. What state must the caller update before asking for another decision?

## 17. Start a worker

In the [playground](/play/), choose **Start a worker**. This exercise supplies a worker and a grant to launch it.

```
let job = spawn worker
```

Run the line. The shell keeps a reference to the process it started. Now wait for that process.

```
wait job
```

The exercise worker exits with status 7. Waiting observes the process you already started. Looking up the name doesn't start another one.

**Try it.** Mistype the name in the wait command, then correct it. Count the workers started. How would a refusal to launch differ from a worker that ran and returned 7?

## 18. Share a block

Draw two Cells on one machine. One holds verified blocks. The other wants B. Give the downloader a reference that lets it ask the first Cell to read a block.

Now move the serving Cell to another node. Keep the request and validation rule the same. Add a line to the drawing for the network between the two nodes.

**Trace a request.** Where could the connection fail before the provider reads anything? Where could it fail after the provider has produced the bytes? The caller might see silence in either case.

For a closer look at the runtime, read about [communication between Cells](https://docs.wetware.run/docs/explanation/communication-between-cells/).

## 19. Which peer can I call?

Suppose Mina has A and C. Jo has B. We hold only a read capability for Mina. Knowing Jo's address and the identifier of B still leaves us one thing short.

In the [capability exercise](/#grants), treat peer B as Mina and peer A as Jo. Choose **Read B** and request the block. Switch to **Read A** and try again. Then try writing.

An effect tells you that the lookup may make a remote call. A capability gives you authority to use particular operations on a particular service. Read access to Jo's store gives you a way to ask Jo for B. It doesn't give you a way to change the store.

**Your turn.** If the request fails, what evidence would distinguish a refusal from an authorized lookup that found nothing?

## 20. The reply never came

This time both peers can supply B, and you have a read grant for each. Draw two timelines.

1. Mina never receives the request.
2. Mina receives it, reads B and sends a reply that gets delayed.

At your deadline, both timelines look the same. You can try Jo. If Jo replies first, validate the bytes and keep them. A late reply from Mina mustn't add another B to the recording.

**Your turn.** Why is retrying a block read easier to reason about than retrying a request to start a new worker? A timeout tells you how long you waited. It leaves open what the other side did.

[Next · Finish the downloader →](/docs/tutorials/downloader/)
