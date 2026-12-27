# Learn Glia

Start with a string in the shell. Finish with a web crawler running on two machines.

Our entire site fits on a napkin. The front page links to three other pages. One of them links back. By the end you’ll be able to put a worker to sleep halfway through a crawl, finish without it and explain why waking it up again doesn’t change your answer.

## Build a distributed web crawler

1. [Your first link](/docs/tutorials/first-steps/) · Turn a path into a URL, give the operation a name and run it from a file.
2. [Five links, three destinations](/docs/tutorials/links/) · Count links from a pipe and build a table that remembers how often each path occurred.
3. [Follow the links](/docs/tutorials/frontier/) · Turn a single page into a list of jobs and make sure a link back home can’t keep you busy forever.
4. [Read a web page](/docs/tutorials/web/) · Fetch HTML with a limited reader, resolve relative links and decide which ones to follow.
5. [Give a worker a job](/docs/tutorials/workers/) · Run the same worker on your laptop and a friend’s machine.
6. [Finish the crawl](/docs/tutorials/recovery/) · Lose a reply, retry the job and watch the original answer arrive too late.

## How to use this book

The shell examples build on one another within a chapter group. Submit one definition at a time. Each **Run** panel is an independent scratchpad using the Glia parser and a teaching evaluator. It starts fresh and checks values as it runs. The final crawl simulation uses four fixed pages and never sends requests.

The book follows the R3 programming model. The wider library examples are design sketches, including strings, collections, HTTP, URLs, HTML and worker bindings. They show the intended programs and expected results. See [what works where](/docs/reference/#what-works-where) for the distinction between an editable example and an installed command.

Already working through [Learn Wetware](https://docs.wetware.run/docs/tutorials/)? You can reuse your `paths.txt`, controller and worker pool. Here we’ll spend more time on the code inside them.

## Second project · A peer-to-peer downloader

Keep going with a recording split across two stores. This independent project uses its own chapter numbers. The notebooks let you listen to the result, take a peer offline and repair a corrupt reply.

1. [Plan the storage](/docs/tutorials/storage/) · Calculate how much space to reserve for a recording.
2. [From the shell to a command](/docs/tutorials/commands/) · Follow one byte through a program.
3. [Put a file back together](/docs/tutorials/files/) · Use lists and maps to recover playback order.
4. [Ask a peer](/docs/tutorials/peers/) · Give a worker access to one store.
5. [Finish the downloader](/docs/tutorials/downloader/) · Recover from a lost reply, a corrupt block and a restart.

[Start with your first link →](/docs/tutorials/first-steps/)
