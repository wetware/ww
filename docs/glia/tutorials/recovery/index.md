# Finish the crawl

Alice’s laptop goes to sleep just after her worker takes About. The other workers finish Docs and Contact. The job channel is empty. Are we done?

## 21. Keep the unfinished jobs

Give the controller a table called `pending`. Use each job’s string ID as the key. For this four-page run, keep a separate mapping from IDs to paths.

| ID | Path | Links it will return |
| --- | --- | --- |
| 1 | / | /about, /docs, /contact, /about, /docs |
| 2 | /about | /docs, / |
| 3 | /docs | /contact |
| 4 | /contact | none |

Begin with the home page marked seen and job 1 pending at attempt 1. Every time an answer arrives, the controller does the following before processing the next one.

1. Look up the job. Ignore the reply if the job is finished or the attempt has changed.
2. Count all the links in the accepted answer.
3. Pass each link through `discover`. Assign IDs to fresh paths in discovery order. Record their first attempts before sending them out.
4. Remove the answered job. If the pending table is empty, report the totals.

A worker can take a job long before its answer arrives. That’s why we check the table even when there’s nothing left to send.

## 22. Accept an answer once

Try the decision by itself in the shell.

```
let current pending id attempt_no !pure =
  match Map::get id pending {
    case None -> false
    case Some expected -> expected == attempt_no
  }
```

After the first three answers, only About is outstanding. Suppose we give it a second try.

```
let waiting = {"2": 1}
let retrying = waiting | Map::insert "2" 2
```

```
(current waiting "2" 1, current retrying "2" 1, current retrying "2" 2)
```

Expect `(true, false, true)`. We changed one binding in the controller. Nothing about the old reply changed. It still carries the number 1.

Here’s the same decision for the four-page controller. Keep `discover` from Part III. The return value pairs the new state with the fresh paths to schedule. The caller records those jobs before accepting another reply.

```
let accept state reply =
  let (seen, pending, total) = state in
  let (id, attempt_no, outgoing) = reply in
  let key = Int::to_string id in
  if current pending key attempt_no then
    let (known, fresh) = outgoing | List::fold discover (seen, []) in
    let left = pending | Map::remove key in
    ((known, left, total + List::length outgoing), List::reverse fresh)
  else (state, [])
```

For the fixed site, the home page discovers all three remaining jobs. The later replies can’t add new jobs. Here’s the state just before the replacement worker answers.

```
let seen = {"/": (), "/about": (), "/docs": (), "/contact": ()}
let before = (seen, retrying, 6)
let (finished, _) = accept before (2, 2, ["/docs", "/"])
```

```
accept finished (2, 1, ["/docs", "/"])
```

Expect the same four keys, an empty pending map, eight links and no fresh paths. A duplicate answer from attempt 2 would also find the job gone.

### Turn discoveries into jobs

That leaves one gap. How do you get from a list of new paths to messages you can send? Keep the next unused number alongside the unfinished jobs. Build the messages locally before sending any of them.

```
let assign batch path =
  let (next, pending, jobs) = batch in
  let key = Int::to_string next in
  let tracked = pending | Map::insert key 1 in
  (next + 1, tracked, [(next, 1, path), ..jobs])

let advance controller reply =
  let (next, state) = controller in
  let ((seen, pending, total), fresh) = accept state reply in
  let (number, tracked, jobs) =
    fresh | List::fold assign (next, pending, [])
  in
  ((number, (seen, tracked, total)), List::reverse jobs)
```

Start at 2 because Home already has job 1. Try it without starting any workers.

```
let initial = (2, ({"/": ()}, {"1": 1}, 0))
let first_reply = (1, 1, links "/")
let (controller, jobs_to_send) = advance initial first_reply
```

Inspect `jobs_to_send`. You should see `[(2, 1, "/about"), (3, 1, "/docs"), (4, 1, "/contact")]`. Pass `first_reply` to `advance controller` again. This time the list of jobs is empty.

In the pool, start by submitting `(1, 1, "/")`. Each time the controller receives a result, keep the new controller value and send its jobs through `submit`. Retain the assignment for each ID until it finishes so a retry uses the same path. Drain the acknowledgement channel independently. An acknowledgement tells you which attempt started. It never completes a job.

For this exercise the controller stays alive. To survive a controller restart you would also need to save the assignment, attempt and accounting state together before dispatch.

## 23. Put a worker to sleep

In the simulation, accept Home first. Finish Contact and Docs while About is away. You should have six links. Retry About locally, then deliver Alice’s delayed reply.

**Crawl simulation**

Try a second run. Deliver the stale answer *before* the replacement finishes. Is it still safe to ignore? Yes. The controller advanced the attempt before sending the replacement. It can already tell which reply it wants.

For a real two-machine run, follow [Crawl a small site](https://docs.wetware.run/docs/tutorials/crawl-a-site/) with the worker from Part V. Hold Alice’s first attempt at the test gate after its acknowledgement. Release the gate after the local retry. Compare the controller’s trace with your simulation.

## 24. Check your result

| Check | Expected |
| --- | --- |
| Distinct pages, including home | 4 |
| Accepted links, including repeats | 8 |
| Outstanding jobs | 0 |
| Extra links from a late About reply | 0 |

If you get ten links, check whether you counted before verifying the attempt. If you get six, check whether you stopped while About was in flight. If the crawl keeps circling, look at the moment you put a path in `seen`.

The answer was counted once. The visit may have happened twice. That distinction matters as soon as a worker does anything more consequential than reading a page.

## Where to go next

A live page can change between attempts. Keep the URL you requested and the content identifier of the document you accepted. Another cell can then build a search index from that exact version. [Sharing data across cells](/docs/explanation/sharing/) explains how a worker can read an immutable snapshot while the crawler keeps going.

To turn the exercise into a service, [follow the crawler through Wetware](https://docs.wetware.run/docs/explanation/distributed-execution/). To see what it takes to verify the bytes at the other end of a link, [build a peer-to-peer downloader](/docs/tutorials/storage/).
