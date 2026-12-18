# Ask a peer

*Glia parses your edits. A local teaching evaluator runs them with simulated services. It doesn’t check types or effects statically.*

## 16. Who should we ask?

Mina holds blocks 8 and 32. Jo holds 16 and 32. We want block 16. A request may already be on its way. Should we send another one?

Let's decide without contacting anyone. Suppose we know how many copies we still need and how many requests are pending. The book supplies `Lab::positive`, which returns `Some 1` for a positive integer and `None` otherwise.

```glia example=32 mode=f scenario=normal input=
let plan needed pending !pure =
  let gap = needed - pending in
  Option::fold 0 Byte::to_i32 (Lab::positive gap)

let ask = plan 1 0
let wait = plan 1 1
let done = plan 0 0
let decisions = (ask, (wait, done))
```

*Expected value (1, (0, 0))*

Here 1 means “issue one more request.” Zero means “don't issue one.” You can inspect the starting state to tell whether you're waiting or finished.

**Try it.** Call `plan 3 1`. Two copies are unaccounted for. Why does the function propose just one action? Record that action as pending and call it again. Repeat until the gap closes.

A decision is a value. Running the decision twice with identical inputs proposes the same action twice. The caller has to record a request before another decision sees the state. If you miss that update, two workers can both think they're first.

## 17. Start a worker

In the [guided shell](https://glia.wetware.run/play/), choose **Start a worker**. Run the following phrases one at a time. This fixture supplies a worker and a grant to launch it.

```
let job = spawn worker
wait job
```

The exercise worker exits with status 7. Waiting observes the process created by the binding. The notebook below models the same distinction with explicit operations and small numeric tickets. A ticket in this model is just a number. A real process reference carries authority.

```glia example=33 mode=f scenario=normal input=
let job = perform Lab::worker ()
let first = perform Lab::wait job
let second = perform Lab::wait job
let observations = (first, second)
```

*Expected value (7, 7)*

Read the event log. How many times does it say **Started**? Now delay the start by putting it inside a function.

```glia example=34 mode=f scenario=normal input=
let start () = perform Lab::worker ()
let a = start ()
let b = start ()
let tickets = (a, b)
```

*Expected value (1, 2)*

**Predict the edit.** Replace `let b = start ()` with `let b = a`. Does the second worker still exist? This is the same question we asked when we copied the first byte twice.

An exit status describes a process that ran. A denial of permission to launch means no process started. Retrying without finding out which occurred can duplicate work.

## 18. Share a block

For the next few exercises, the notebook supplies read operations for two pretend stores. Give either one an integer identifier. It sends back an optional byte. Here's how to make a request.

```glia example=35 mode=f scenario=normal input=
let mina id = perform Lab::mina id
let jo id = perform Lab::jo id

let ask read id = read id
let first = ask mina 16
let second = ask jo 16
let replies = (first, second)
```

*Expected value (None, Some 16)*

The caller chooses which read function to pass. The body of `ask` doesn't need a hostname or a special case for Jo. Change both requests to 32. Which provider can you use now?

Let's give the caller a better guarantee. Have it check whatever comes back.

```glia example=36 mode=f scenario=normal input=
let fetch read id =
  let reply = read id in
  let missing = Byte::of_i32 (-1) in
  Option::fold missing (Lab::check id) reply

let fromMina = fetch (func id -> perform Lab::mina id)
let fromJo = fetch (func id -> perform Lab::jo id)
let results = (fromMina 16, fromJo 16)
```

*Expected value (None, Some 16)*

**Switch the scenario to “Corrupt reply.”** Jo returns hexadecimal 11, which is 17. The raw request above would accept those bytes. The second program refuses them. Look at its log and result together.

In Wetware the serving Cell could live on this machine or another one. The operation has to be provided through a grant. The lab models the call boundary. It doesn't implement a Glia service, discovery or the wire protocol.

## 19. Which peer can I call?

You want to delegate a very specific job. Give a helper a way to ask for the middle block. Keep the choice of store and identifier outside it.

```glia example=37 mode=f scenario=normal input=
let readOne read id = func () -> read id
let jo id = perform Lab::jo id
let readMiddle = readOne jo 16

let worker get = get ()
let result = worker readMiddle
```

*Expected value Some 16*

The worker receives a function with a unit argument. It can ask for the same block again. Through that argument alone, it can't supply another identifier or write anything.

**Change the grant.** Choose “No Jo grant.” Run it again. A refusal is different from the `None` Mina returned for a missing block. Now replace the last line with `let result = readMiddle`. Constructing the function makes no request at all.

This illustrates how to design a narrow interface. The notebook doesn't isolate the worker. A worker that also had access to a general read operation could still use it. Enforcing the boundary requires a separately confined Cell whose actual grants match that interface.

Try the [capability exercise](https://glia.wetware.run/#grants). Peer B plays Mina here, and peer A plays Jo. Try a read and a write through each reference. Which part depends on the store's contents? Which part depends on the operations you were granted?

## 20. The reply never came

Lee offers a backup copy of 16. Let's try Jo first. There's a tempting way to write the fallback.

```glia example=38 mode=f scenario=normal input=
let keep b = Byte::of_i32 (Byte::to_i32 b)
let first = perform Lab::jo 16
let result = Option::fold (perform Lab::backup 16) keep first
```

*Expected value Some 16*

Read the log. Jo had the block. **Why did we ask Lee too?** Glia evaluates the arguments to a function before it calls the function. By the time the fold chooses a result, we've paid for both requests.

Delay the backup by putting the operation inside a function. Now let both branches of the fold return functions. Call only the one that wins.

```glia example=39 mode=f scenario=normal input=
let orElse first backup =
  let keep b = func () -> Byte::of_i32 (Byte::to_i32 b) in
  let chosen = Option::fold backup keep first in
  chosen ()

let first = perform Lab::jo 16
let result = orElse first (func () -> perform Lab::backup 16)
```

*Expected value Some 16*

**Run three cases.** With normal replies, only Jo appears. With “Jo times out,” Lee should appear too. With “Corrupt reply,” the code accepts the wrong byte. Repair it by checking Jo's reply *before* choosing whether to try Lee.

The lab records a timeout in the trace and gives the retry policy `None`. A real transport must keep the distinction between a timeout and a definite miss. The request might have arrived even though the reply didn't. Think about why it matters more when the request starts a worker.

[Next · Finish the downloader →](/docs/tutorials/downloader/)
