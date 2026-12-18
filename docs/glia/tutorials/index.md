# Write your first function

You want three copies of a file, one on each of three peers. How much space will they take together?

Open the [shell exercise](/#shell). The simulation starts with this definition.

```
let storage size = size * 3
```

Read it from left to right. The function is called `storage`. It takes one argument, `size`, and returns three times that value.

## Call it

Select **Run line** to keep the definition in your session. The next line supplies a file size in MiB.

```
storage 64
```

Run it. The result is **192**. The space between the function and its argument means “apply this function to this value.”

## Change the input

Replace the next line with the following expression.

```
storage 20
```

You get **60**. The shell still knows what `storage` means.

## Recover from a mistake

Try `storag 20`. The simulation tells you the input is outside its supported examples. Correct the name and try again. Your definition is still there.

Select **Reset** to start over. The browser exercise accepts one multiplication function at a time. It does not allocate storage or contact peers.

Next, [see what a function can do](/#effects) besides returning a value.
