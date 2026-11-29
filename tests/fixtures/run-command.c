// A stock WASI P3 command with no Wetware imports. Build with WASI SDK 34.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc == 2 && strcmp(argv[1], "wait") == 0) {
        if (write(STDOUT_FILENO, "ready", 5) != 5) return 1;
        // Remain alive until the CLI closes stdin or the Host kills the Cell.
        return getchar() == EOF ? 0 : 1;
    }
    if (argc != 4 || strcmp(argv[0], argv[3]) || strcmp(argv[1], "--flag") ||
        strcmp(argv[2], "two words")) return 2;

    // Exceed every pipe capacity before consuming stdin. Both output streams
    // and the CLI's stdin writer must be allowed to progress concurrently.
    unsigned char block[4096];
    for (size_t i = 0; i < sizeof block; ++i) block[i] = (unsigned char)i;
    for (int i = 0; i < 64; ++i) {
        if (fwrite(block, 1, sizeof block, stderr) != sizeof block ||
            fwrite(block, 1, sizeof block, stdout) != sizeof block) return 3;
    }
    int n;
    while ((n = read(STDIN_FILENO, block, sizeof block)) > 0) {
        if (fwrite(block, 1, n, stdout) != (size_t)n) return 4;
    }
    if (n < 0 || fflush(stdout) || fflush(stderr)) return 5;
    // Returning from main exposes only the WASI run result (success/error).
    // _Exit calls wasi:cli/exit.exit-with-code for an explicit numeric status.
    _Exit(37);
}
