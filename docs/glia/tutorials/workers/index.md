# Give a worker a job

When a page takes a second to arrive, we could spend that second visiting another one. We’ll keep one controller in charge of the crawl and let several workers read pages for it.

For the next two parts, use the four-page `links` function from [Follow the links](/docs/tutorials/frontier/#9-put-a-website-in-a-function). Everyone gets the same pages, and we can interrupt a worker without sending duplicate HTTP requests.

## 17. Start with a message

Give the home page job number 1. This is our first attempt to read it.

```
let job = (1, 1, "/")
```

Keep the job number and attempt number in the reply. Otherwise a delayed answer can look exactly like the one you’re waiting for.

```
let visit (id, attempt_no, path) =
  (id, attempt_no, links path)
```

```
visit (2, 1, "/about")
```

Expect `(2, 1, ["/docs", "/"])`. Change the path to `"/contact"`. The list is empty, but you still have enough information to finish job 2.

This `visit` belongs to the worker. The controller keeps its own `discover` function. A worker needn’t know which pages the other workers have seen.

## 18. Connect the cells

A channel has two ends. Someone with the writer can send a message. Someone with the reader can take one. Give the worker a reader for jobs and writers for acknowledgements and results.

```
let process acks results job =
  let (id, attempt_no, _) = job in
  let _ = Channel::send acks (id, attempt_no) in
  Channel::send results (visit job)

let worker jobs acks results =
  Channel::receive jobs
  | Stream::each (process acks results)
```

The first message says “I took this job.” The second says “Here’s what I found.” Acknowledging a job never adds to the link count.

The partial application on the last line captures the two writers. Each arriving job supplies the last argument. You used the same trick when you gave `read_page` a client and a base URL.

**Try it.** Put `!pure` just before the equals sign on `process`. Which two calls would the checker object to? Both sends. Even a worker that reads its page entirely from memory needs effects to report its progress. Remove the annotation before continuing.

## 19. Run locally first

Use the [Wetware worker pool](https://docs.wetware.run/docs/tutorials/worker-pool/) with the [acknowledgement channel](https://docs.wetware.run/docs/tutorials/recover-work/). In the controller session, `local` is an executor for the worker build you approved. The following bindings are the controller side of the exercise.

```
let jobs = Channel::create 16
let acks = Channel::create 16
let results = Channel::create 16

let start executor =
  Executor::spawn executor
    (Channel::reader jobs)
    (Channel::writer acks)
    (Channel::writer results)

let a = start local
let submit = Channel::send (Channel::writer jobs)
```

```
submit (1, 1, "/")
```

Read one message from each return channel in the controller.

```
let take_one channel =
  Channel::receive (Channel::reader channel)
  | Stream::take 1
  | Stream::each (IO::println stdout)
```

```
take_one acks
```

Expect `(1, 1)`. Now run `take_one results`. Expect the same pair of numbers followed by all five links. The channels are independent. If the result arrives first, a late acknowledgement mustn’t reopen a finished job.

These bounded channels are ample for four pages. For a larger site, keep reading replies while you submit work. If the controller blocks on a full job channel while every worker waits for room to send a result, nobody can make progress.

## 20. Move one worker

Start a fresh pool with three workers. Keep the controller and channels on your machine.

```
let a = start local
let b = start local
let c = start local
```

Alice has offered a slot on her machine. Follow [Add another machine](https://docs.wetware.run/docs/tutorials/distribute-workers/) to agree on the exact build, check Alice’s node identity and obtain an executor for that worker. The crawler has different code from Wetware’s original counter, so both of you must approve the crawler build.

Start the next pool with a single change.

```
let c = start alice
```

Send another home-page job. Verify placement from the worker’s node identity. Seeing five links proves the calculation came back. It can’t tell you where it ran.

Alice gets to choose what can run on her machine. You choose which references go into the worker. This worker gets three channel ends. It has no need for the controller’s map, your shell session or an unrestricted HTTP client.

**Try it in the notebook.** This simulation starts one worker and waits for its exit code. Add a second wait on the same handle. Then compare that with calling `Lab::worker` twice.

```glia example=504 mode=f scenario=normal input=
let handle = perform Lab::worker ()
let status = perform Lab::wait handle
```

*Expected value 7*

The trace shows simulated launches. A handle is a value you can keep. The expression that created it is work you may not want to repeat.

[Next · Finish the crawl →](/docs/tutorials/recovery/)
