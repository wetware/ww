import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
const decode = v => [Number(v>>32n),Number(BigInt.asIntN(32,v))];
for(const kind of ['attempt','uncaught']){
  for(const rejected of [false,true]){
    const binary=await fs.readFile(new URL(kind+'.wasm',import.meta.url));
    const {instance}=await WebAssembly.instantiate(binary);
    const {begin,advance}=instance.exports;
    assert.deepEqual(decode(begin(13)),[1,0]);
    assert.throws(()=>begin(99),WebAssembly.RuntimeError);
    assert.deepEqual(decode(advance(0,37)),[2,37]);
    assert.deepEqual(decode(advance(0,51)),[3,51]);
    const actual=decode(rejected?advance(1,9):advance(0,29));
    assert.deepEqual(actual,rejected?(kind==='attempt'?[4,-7]:[5,9]):[4,42]);
    assert.throws(()=>advance(0,100),WebAssembly.RuntimeError);
    console.log(kind,rejected?'rejected':'fulfilled',actual);
  }
}
