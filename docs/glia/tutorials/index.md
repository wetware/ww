# Learn Glia

A friend sends you a field recording. You have the beginning and the end. Two people have the missing middle. One goes offline halfway through. Can you finish the download? How will you know you got the right recording?

We'll build up to a small downloader that you can break, repair and run again. Along the way you'll write a command that copies bytes, decide which peer to ask for a missing piece and recover from a corrupt reply.

**Start here.** If you've written a little code in any language, turn to chapter 1. Already comfortable with ML? Try the experiment in chapter 8. Here for the network? Start with the four bytes in chapter 11.

**Using this edition.** Each notebook exercise starts fresh. Chapter 12 also includes a [collections walkthrough](/docs/tutorials/files/#12-follow-the-list) for the planned installed shell. Its examples share one session. Select **Run** to see a value, change the code and run it again. The notebook displays the last definition's value. A file with `main` runs as a command instead. Input and output bytes appear in hexadecimal. If you have the text edition, work through the predictions beside each example.

**What runs here.** The interactive edition uses Glia's Rust parser for syntax. A small teaching evaluator runs the examples locally. It checks values as it encounters them and cannot certify types, effects or production support. Names beginning with `Lab::` belong to this book. They supply a tiny test environment with simulated stores, workers and peers. Nothing contacts a real peer.

[Start with three copies →](/docs/tutorials/first-steps/)

## The course

1. [Your first few minutes](/docs/tutorials/first-steps/) · Calculate how much space you need. Give a calculation a name, call it again and recover from a typo.
2. [From the shell to a command](/docs/tutorials/commands/) · Pass a function to another function, see what the compiler can infer and follow a byte from input to output.
3. [Put a file back together](/docs/tutorials/files/) · Explore lists and maps. Reconstruct a recording from pieces that arrive out of order. Find out what happens when two pieces are identical.
4. [Ask a peer](/docs/tutorials/peers/) · Decide who to ask for a missing piece. Give a worker just enough authority to fetch it.
5. [Finish the downloader](/docs/tutorials/downloader/) · Survive a lost reply, a corrupt block and a restart.

## What you can try today

The examples run in this reader. The [guided shell](/play/) has two separate simulations.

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
