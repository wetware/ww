set -eu
id
stat -c '%u:%g:%a %n' /etc/shadow
test "$(stat -c '%u:%g:%a' /etc/shadow)" = 0:42:640
cat /proc/self/uid_map /proc/self/gid_map
grep -E '^(Cap|NoNewPrivs|Seccomp)' /proc/self/status
awk '$5=="/"' /proc/self/mountinfo
sleep .2
