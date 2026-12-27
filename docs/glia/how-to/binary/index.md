# Keep a reusable binary

Once you’re happy with [first.glia](/docs/how-to/pipes/), save a component you can run again.

```sh
ww glia compile first.glia -o first.wasm
printf 'Glia' | ww run first.wasm
```

Expect **G**. Compare the source and component paths with the same input.

```sh
printf 'Glia' | ww run first.glia > from-source.bin
printf 'Glia' | ww run first.wasm > from-binary.bin
cmp from-source.bin from-binary.bin
```

Check that each run succeeded. Then a silent `cmp` with status zero means the bytes agree. Two failed commands can also leave two empty files.

If you change the source, run it directly while editing. Recompile when you want to replace the saved component. Whoever runs that component needs their own [execution grant](/docs/explanation/execution/#can-i-borrow-your-compiler).
