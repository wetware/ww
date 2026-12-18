# Learn Glia

A friend sends you a field recording. You have the beginning and the end. Two people have the missing middle. One goes offline halfway through. Can you finish the download? How will you know you got the right recording?

We'll work up to those questions one small program at a time. If you've written a little code in another language, you know enough to start.

[Start with three copies →](/docs/tutorials/first-steps/)

## The course

1. [Your first few minutes](/docs/tutorials/first-steps/) · Calculate how much space you need. Give a calculation a name, call it again and recover from a typo.
2. [From the shell to a command](/docs/tutorials/commands/) · Pass a function to another function, see what the compiler can infer and follow a byte from input to output.
3. [Put a file back together](/docs/tutorials/files/) · Reconstruct a recording from pieces that arrive out of order. Find out what happens when two pieces are identical.
4. [Ask a peer](/docs/tutorials/peers/) · Decide who to ask for a missing piece. Give a worker just enough authority to fetch it.
5. [Finish the downloader](/docs/tutorials/downloader/) · Survive a lost reply, a corrupt block and a restart.

## What you can try today

This is the first edition of a course in progress. The [playground](/play/) simulates two short shell exercises. You can try both without installing anything. Where a lesson goes beyond those exercises, we'll work through the expected behavior together. The later chapters are design exercises for the file-sharing project.

If you're already comfortable with ML, try [the command](/docs/tutorials/commands/) first. If you design protocols, jump to [the missing block](/docs/tutorials/files/) and follow it through the last three parts.

## Write your first function

Try the original [shell exercise](/#shell). One recording takes 64 MiB. We want three copies.

```
let storage size = size * 3
```

## Call it

Select **Run line** to keep the definition. Run the next line to get 192.

```
storage 64
```

## Change the input

Replace the next line with `storage 20`. You should get 60.

## Recover from a mistake

Try `storag 20`, then correct the name. The shell still remembers the function.

[Continue to Part I →](/docs/tutorials/first-steps/)
