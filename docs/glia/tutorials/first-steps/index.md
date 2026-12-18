# Your first few minutes

Start in the [playground](/play/). The first example runs in a guided simulation. We'll use it to calculate storage, then explore how the same idea works in the wider language.

## 1. Three copies

You have a 64 MiB recording and want to keep a copy on each of three peers. How much space will they use altogether?

```
let storage size = size * 3
```

Read the line from left to right. The function is called `storage`. It takes one argument, `size`, and returns three times that value. Select **Run line**. You've taught the shell how to answer the question. Now ask it.

```
storage 64
```

The result is **192**. In Glia the space between the function and its argument means “call this function with this value.” If you'd usually write `storage(64)`, you already know what this does.

**Try it.** Replace the next line with `storage 20`. Then change the definition to make two copies and try 20 again. You should see 60, then 40. Glia knows about numbers. We chose to count in MiB.

## 2. Give the parts names

Suppose we also keep an 8 MiB index. There's only one index for the whole collection. These next examples show Glia expressions you can read through. They go beyond the guided simulation.

```
let size = 64
let copies = 3
let index = 8
let total = size * copies + index
```

Each `let` gives a name to a value. Once you've calculated `total`, using that name gives you the result. It doesn't run the calculation again.

When you only need a name for one expression, use `in`.

```
let subtotal = size * copies in subtotal + index
```

Here `subtotal` is visible only after `in`, inside that expression.

**Try it on paper.** Compare `size * copies + index` with `(size + index) * copies`. The first gives 200. The second gives 216. How many indexes did you just pay for?

## 3. Teach the shell a new trick

You could write a separate function for every number of copies. Or you could turn the copy count into another argument.

```
let space copies size = copies * size
```

Now `space 3 64` gives 192. What happens if you stop after the 3?

```
let triple = space 3
let double = space 2
```

You get a function waiting for the size. Calling `triple 20` gives 60, while `double 20` gives 40. Supplying some arguments now and the rest later is called **partial application**.

The inferred type of `space` reads `i32 → i32 → i32`. Give it an integer and you get a function from an integer to an integer. The arithmetic tells Glia what kind of values belong here.

**Your turn.** Keep two copies of a 64 MiB recording and three of a 20 MiB recording. Write the total using both functions. Check your answer against 188 MiB.

## 4. A mistake worth making

Back in the playground, select **Reset** and run the original definition. Try `storag 20`. Correct the spelling and run it again. The earlier definition survived.

Now consider a different mistake in a full Glia session.

```
storage storage
```

Both names exist. The problem is that the second one stands for a function, and multiplication needs a number. When you get stuck, ask two questions. What value does the caller need here? What value did I give it?

A failed phrase leaves earlier successful bindings available. That doesn't undo a message already sent to a peer. We'll return to that distinction when we start a worker.

[Next · From the shell to a command →](/docs/tutorials/commands/)
