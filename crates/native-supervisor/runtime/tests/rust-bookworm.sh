set -eu
id
cat /proc/self/uid_map /proc/self/gid_map
grep -E '^(Cap|NoNewPrivs|Seccomp)' /proc/self/status
awk '$5=="/"' /proc/self/mountinfo
check() {
  stat -c '%u:%g:%a %n' "$1"
  test "$(stat -c '%u:%g:%a' "$1")" = "$2" || exit 1
}
check /etc/shadow 0:42:640
check /usr/bin/passwd 0:0:4755
check /usr/bin/ssh-agent 0:101:2755
check /var/cache/apt/archives/partial 42:0:700
check /var/log/apt/term.log 0:4:640
check /var/log/btmp 0:43:660
check /var/mail 0:8:2775
check /usr/local/share/fonts 0:50:2775
stat -c '%i %h %n' /usr/bin/bunzip2 /usr/bin/bzcat /usr/bin/bzip2
test /usr/bin/bzcat -ef /usr/bin/bunzip2
test /usr/bin/bzip2 -ef /usr/bin/bunzip2
test -L /bin
if chown 42 /work; then exit 2; fi
if unshare -Ur true; then exit 3; fi
rustc --version
cargo --version
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=1 HOME=/root
cd /work || exit 1
test ! -e target && test ! -e src && test ! -e Cargo.lock || exit 4
mkdir src
cat > Cargo.toml <<'TOML'
[package]
name = "offline-probe"
version = "0.1.0"
edition = "2021"
TOML
cat > src/lib.rs <<'RUST'
pub fn result() -> u32 { 40 + 2 }
#[test]
fn check() { assert_eq!(result(), 42); }
RUST
cargo generate-lockfile --offline
build() {
  start=$(date +%s%N)
  cargo build --offline --locked -v >"$1.log" 2>&1 || { cat "$1.log"; exit 1; }
  echo "pid=$$ $1 elapsed_ns=$(($(date +%s%N)-start))"
  cat "$1.log"
  grep -q "$2" "$1.log"
  cp target/debug/liboffline_probe.rlib probe.rlib
  sha256sum src/lib.rs Cargo.lock probe.rlib
  echo 'fn main(){println!("value={}",offline_probe::result())}' > check.rs
  rustc --edition 2021 check.rs --extern offline_probe=target/debug/liboffline_probe.rlib -o check
  ./check
}
build cold Compiling
cargo test --locked --offline
build unchanged Fresh
cargo test --locked --offline
sed -i 's/40 + 2/41 + 2/;s/result(), 42/result(), 43/' src/lib.rs
build incremental Compiling
grep -q 'incremental=' incremental.log
test -d target/debug/incremental
cargo test --locked --offline
# Check direct syscall dispositions on namespace requests on arm64.
cat > policy.c <<'C'
#define _GNU_SOURCE
#include <errno.h>
#include <linux/sched.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <unistd.h>
int main(void) {
    if (syscall(SYS_clone3, NULL, 0) != -1 || errno != ENOSYS) return 1;
    if (syscall(SYS_clone, CLONE_NEWUSER | 17, NULL, NULL, NULL, 0) != -1 || errno != EPERM) return 2;
    puts("clone3 ENOSYS, clone(CLONE_NEWUSER) EPERM");
}
C
cc policy.c -o policy
./policy
