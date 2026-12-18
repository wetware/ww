# Your first few minutes

*Glia parses your edits. A local teaching evaluator runs them with simulated services. It doesn’t check types or effects statically.*

## 1. Three copies

The recording takes 64 MiB. You want one copy on each of three peers. How much space will they use altogether?

```glia example=1 mode=p scenario=normal input=
64 * 3
```

*Expected value 192*

That's 192 MiB. Now imagine a friend asks about a second recording. You could change the 64. But what you'd really like to keep is the rule.

```glia example=2 mode=f scenario=normal input=
let storage size = size * 3
let answer = storage 64
```

*Expected value 192*

Read the first line from left to right. The function is called `storage`. It takes one argument, `size`. Its answer is the expression on the right of the equals sign. In Python or JavaScript you might write `storage(64)`. In Glia a space does the job.

The second line gives the result a name. There's nothing special about `answer`. Change it to `spaceNeeded`. The number stays the same.

**Try it.** Replace 64 with 20. Then change the rule to keep two copies. You should see 60, then 40. Glia knows about the numbers. We chose to count in MiB.

In the [guided shell](https://glia.wetware.run/play/), run the definition once and then enter `storage 20` on its own. The shell remembers successful definitions between phrases. In this book each panel includes its own setup so you can jump straight to any lesson.

## 2. Give the parts names

We also need an 8 MiB index to tell us where the recordings are. We'll keep one index for the whole collection.

```glia example=3 mode=f scenario=normal input=
let size = 64
let copies = 3
let index = 8
let total = size * copies + index
```

*Expected value 200*

Now put parentheses around `size + index` and multiply that sum by `copies`. The result is 216. You just bought two extra indexes.

Sometimes an intermediate value is useful only while you're answering one question.

```glia example=4 mode=f scenario=normal input=
let budget size =
  let subtotal = size * 3 in
  subtotal + 8

let answer = budget 64
```

*Expected value 200*

The word `in` marks the expression that can use `subtotal`. Outside `budget` that name has no meaning. Replace the last line with `let answer = subtotal` to see what happens.

A binding holds the result of evaluating its right-hand side once. Referring to it again gives you that value. This will matter when the right-hand side reads from a stream or starts a process.

**A limit worth seeing.** These numbers are signed 32-bit integers. Run the expression below, then subtract 1 from the result. Ordinary arithmetic wraps. For a real file size you'll need bounds checks or a suitable wider representation.

```glia example=5 mode=p scenario=normal input=
2147483647 + 1
```

*Expected value -2147483648*

## 3. Teach the shell a new trick

Suppose we want different copy counts for different recordings. Make the copy count another argument.

```glia example=6 mode=f scenario=normal input=
let space copies size = copies * size
let answer = space 3 64
```

*Expected value 192*

Glia can infer the type of `space` from the multiplication. Read `i32 → i32 → i32` one arrow at a time. Give it an integer and you get a function. Give that function an integer and you get an integer.

What would you get if you stopped after the 3?

```glia example=7 mode=f scenario=normal input=
let space copies size = copies * size
let triple = space 3
```

*Expected value function*

Keep the new function. It already knows the copy count. This is called **partial application**.

```glia example=8 mode=f scenario=normal input=
let space copies size = copies * size
let triple = space 3
let double = space 2

let total = double 64 + triple 20
```

*Expected value 188*

Function calls bind more tightly than arithmetic. Read that last line as `(double 64) + (triple 20)`.

**Your turn.** Add a 10 MiB clip that needs four copies. Try it without defining a new function. You should get 228.

## 4. A mistake worth making

Here are three broken programs. Each needs a different repair. Run each before you edit it.

```glia example=9 mode=syntax scenario=normal input=
let storage size = size * 3
let total = storage (20
```

*Syntax error expected*

The parser reached the end while it was waiting for a closing parenthesis. Either add the closing parenthesis or remove the opening one. Parentheses are optional around that single number.

```glia example=10 mode=error scenario=normal input=
let storage size = size * 3
let total = storag 20
```

*Notebook stops here · Unknown name*

This one has a perfectly good shape. The problem is the name. Restore the missing `e`.

```glia example=11 mode=error scenario=normal input=
let storage size = size * 3
let total = storage storage
```

*Notebook stops here · Expected an integer*

Both names exist. The second `storage` stands for a function. Multiplication expects an integer. Replace that second name with 20.

A useful habit when reading a diagnostic is to put a finger on the expression in question. Ask what value belongs there, then what the expression actually supplies. In this notebook the first message comes from the real parser. The other two come from the teaching evaluator. A static checker can catch the type mismatch before evaluation.

**Check yourself.** Change the last argument to `(storage 20)`. Predict the result. The inner call already paid for three copies. The outer one triples that bill again.

[Next · From the shell to a command →](/docs/tutorials/commands/)
