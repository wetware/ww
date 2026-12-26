# Bindings and library versions

## What stays in the shell?

```
let sample = next ()
let again () = next ()
```

Suppose `next` reads a byte. Defining `sample` consumes one immediately. Evaluating `sample` ten times gives you the same saved result. Defining `again` consumes nothing. Every call to `again ()` requests another byte.

The same distinction applies to a running worker. Bind the result of launching one and the session keeps the handle. Waiting on that handle a second time doesn’t launch another worker.

This is why recovering from a bad line can’t mean replaying the entire session. Replaying a definition might read another byte, start a second worker or send a request twice. The shell retains the bindings from successful submissions. See [failed checks](/docs/reference/shell/#failed-checks).

## Why pin the library?

At the prompt you build a function using a library’s idea of a word. Halfway through the session an update changes the text library. Should a function you defined ten minutes ago quietly acquire different behavior?

Glia resolves a session’s modules against one source inventory. A later phrase must keep using that selection or stop if it can no longer do so. The same rule keeps a single build from mixing files from two installations.

A component carries the library code it uses. You can run that component on a compatible machine without installing the source tree there. The receiving machine still decides whether to run it and what to grant it.

That gives you two distinct reasons to keep something. Keep the source and its toolchain identity to reproduce a build. Keep the component to run those particular bytes again.
