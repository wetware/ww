# A single shell retains the project across an explicit Host round trip.
set -eu
export HOME=/root CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=1
cd /work
test ! -e Cargo.toml
test ! -e target
mkdir src
echo "$$" > owner
cat > Cargo.toml <<'TOML'
[package]
name = "offline-probe"
version = "0.1.0"
edition = "2021"
TOML

source_file() {
    cat > src/main.rs <<RUST
fn value() -> u32 { $1 }
fn main() { println!("{}", value()); }
#[test]
fn check() { assert_eq!(value(), $2); }
RUST
}

build() {
    test "$(cat owner)" = "$$"
    cargo build --offline --locked -v > "$1.log" 2>&1 || { cat "$1.log" >&2; exit 1; }
    grep -q "$2 offline-probe " "$1.log"
    test "$(target/debug/offline-probe)" = "$3"
}

source_file '40 + 2' 42
cargo generate-lockfile --offline
build cold Compiling 42
cargo test --locked --offline --quiet >&2
printf R
read -r action
test "$action" = edit
build unchanged Fresh 42
echo 'unchanged Fresh 42'
source_file '40 + 2 + 1' 43
build edited Compiling 43
grep -q 'incremental=' edited.log
test -d target/debug/incremental
cargo test --locked --offline --quiet >&2
echo 'edited Compiling 43'
