# Immutable collections

## Why keep the old version?

Imagine Jo goes offline while you’re deciding where to get B. You can draw up a second plan without Jo, compare it with the first and keep either one. There’s no need to undo a series of edits.

Persistent collections make this practical by sharing unchanged structure. A list with a new first item can reuse the previous list as its tail. Two versions of a map can share the parts untouched by an update. Keeping old versions alive also keeps the data they still refer to.

There’s a limit to what a snapshot tells you. Yesterday’s list of peers can tell you who advertised B yesterday. It can’t tell you who will answer today. And keeping a reference in a collection doesn’t freeze the service at the other end.

That’s why you can replay a plan against a local inventory and get the same answer, while sending the very same requests twice can give you two different outcomes.

[Compare three cache versions in Learn Glia.](/docs/tutorials/files/#keep-both-versions)
