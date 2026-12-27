# Your first link

A link on a home page says `/about`. You can probably guess where it goes. Let’s teach the shell to print the full address.

## 1. Try an expression

Open [Wetware’s interactive shell](/docs/reference/shell/) from your terminal.

```sh
ww glia shell
```

Type the following expression, including the quotes.

```
"/about"
```

The shell gives you back the string `"/about"`. Give it a name.

```
let path = "/about"
```

Now put that name inside a longer string.

```
f"https://field.example{path}"
```

You should see `"https://field.example/about"`. The `f` asks Glia to fill in the braces. Remove it and try again. The braces and the word `path` are now part of the address.

We’ll use `field.example` on paper throughout the course. All the pages we need will fit inside our program. There’s no site to set up or contact.

## 2. Name the operation

Try another page. Rather than edit the address every time, give the changing part a name of its own.

```
let address path = f"https://field.example{path}"
```

```
address "/docs"
```

Expected `"https://field.example/docs"`. The space after `address` is a function call. In Python you’d write `address("/docs")`.

What happens if you now enter `address path`? You get the original About address. The parameter called `path` belongs to the function. Calling it with `"/docs"` left the outer binding alone.

Glia infers the types as you go. When the input needs a particular type, you can say so explicitly. Submit these two lines together.

```
page : string -> string
let page path = address path
```

Read the arrow as “takes a string and returns a string.” Try `page 7`. The shell should reject the number. Now run `page "/"`. The last successful definition is still there.

Our function assumes a path beginning with a single slash. Try `address "about"` to see the problem. Keep that example handy. It will earn us a real URL resolver in [Read a web page](/docs/tutorials/web/).

## 3. Save a program

Save the following in **hello.glia**. The first line is the definition you just used.

```
let address path = f"https://field.example{path}"

let main () =
  address "/about" | IO::println stdout
```

The command receives `stdout` as its output capability. Read `|` as “then.” First build the address, then print it. `main` is the function Wetware calls when you run this file. The empty parentheses stand for a value called *unit*. There’s no path argument for the caller to supply.

Back in your ordinary terminal, run the file.

```sh
ww run hello.glia
```

```
https://field.example/about
```

Change `"/about"` to `"/docs"` and run it again. The shell showed you a string with quotes. Your command writes its contents followed by a newline. Another program can read that line.

## 4. A first experiment

Your home page has five links. You expect two of them to be repeats. How many different pages will you visit next?

```glia example=501 mode=f scenario=normal input=
let destinations links repeats = links - repeats
let answer = destinations 5 2
```

*Expected value 3*

Change the second argument to 5. Glia accepts the calculation, but can a nonempty page have five links and no destinations if every link is valid? We’ve asked the caller for a number we could work out ourselves.

[Next · Count the links →](/docs/tutorials/links/)
