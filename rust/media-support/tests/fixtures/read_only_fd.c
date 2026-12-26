/** @file Test-only dynamic ABI, opened file ownership and incremental decoder proof. */
#define _GNU_SOURCE
#include "rptadv_file_adapter.h"

#include <assert.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

typedef int32_t (*open_fd)(const void *, int, const struct rptadv_media_cancellation *, void **);

static unsigned acquired;
static unsigned released;

static void acquire(void) { ++acquired; }
static void release(void) { ++released; }

static uint32_t cancelled(const void *pointer) { return *(const bool *)pointer; }

/** Our executable also serves as the private deterministic decoder child. */
static int decoder(void) {
    char input[4];
    struct stat metadata;
    assert(fstat(STDIN_FILENO, &metadata) == 0 && S_ISREG(metadata.st_mode));
    assert(metadata.st_size == (off_t)129 * 1024 * 1024);
    assert(lseek(STDIN_FILENO, 0, SEEK_CUR) == 0);
    assert(read(STDIN_FILENO, input, sizeof(input)) == sizeof(input));
    assert(!memcmp(input, "test", sizeof(input)));
    const unsigned char first[] = {
        'R', 'I', 'F', 'F', 44,  0,   0,   0,   'W',  'A',  'V', 'E', 'f',  'm',  't',  ' ',
        16,  0,   0,   0,   3,   0,   1,   0,   0x22, 0x56, 0,   0,   0x88, 0x58, 1,    0,
        4,   0,   32,  0,   'd', 'a', 't', 'a', 8,    0,    0,   0,   0,    0,    0x80, 0x3e,
    };
    assert(write(STDOUT_FILENO, first, sizeof(first)) == sizeof(first));
    const char *value = getenv("RPTADV_FIXTURE_GATE");
    assert(value);
    int gate = atoi(value);
    char proceed;
    assert(read(gate, &proceed, 1) == 1 && proceed == '+');
    const unsigned char final[] = {0, 0, 0x80, 0xbe};
    assert(write(STDOUT_FILENO, final, sizeof(final)) == sizeof(final));
    return 0;
}

static uint64_t now_ms(void) {
    struct timespec ts;
    assert(clock_gettime(CLOCK_MONOTONIC, &ts) == 0);
    return (uint64_t)ts.tv_sec * 1000 + (uint64_t)ts.tv_nsec / 1000000;
}

static struct rptadv_media_step next(const struct rptadv_file_descriptor *api, void *stream,
                                     const struct rptadv_media_cancellation *cancel, float *pcm) {
    const uint64_t watchdog = now_ms() + 4000;
    for (;;) {
        struct rptadv_media_step event;
        assert(api->step_stream(stream, cancel, pcm, 8, &event) == RPTADV_MEDIA_OK);
        if (event.kind != RPTADV_MEDIA_STEP_PENDING) {
            return event;
        }
        assert(now_ms() < watchdog);
        const struct timespec delay = {0, 1000000};
        (void)nanosleep(&delay, NULL);
    }
}

static void reject(open_fd open, void *owner, const struct rptadv_media_cancellation *cancel,
                   int fd) {
    const unsigned before = acquired;
    void *stream = (void *)1;
    assert(open(owner, fd, cancel, &stream) != RPTADV_MEDIA_OK);
    assert(!stream && acquired == before);
}

static void exercise(const struct rptadv_file_descriptor *api, open_fd open, void *owner,
                     bool by_handle, bool by_cancel) {
    int gate[2];
    assert(pipe(gate) == 0 && fcntl(gate[1], F_SETFD, FD_CLOEXEC) == 0);
    char number[32];
    const int length = snprintf(number, sizeof(number), "%d", gate[0]);
    assert(length > 0 && (size_t)length < sizeof(number));
    assert(setenv("RPTADV_FIXTURE_GATE", number, 1) == 0);

    // The caller creates and authorizes this private synthetic ordinary file.
    char path[] = "fd-source.XXXXXXXX";
    int writable = mkstemp(path);
    assert(writable >= 0);
    assert(write(writable, "test", 4) == 4);
    assert(ftruncate(writable, (off_t)129 * 1024 * 1024) == 0);
    int readable = openat(AT_FDCWD, path, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    assert(readable >= 0);
    bool is_cancelled = false;
    struct rptadv_media_cancellation cancel = {&is_cancelled, cancelled};
    const unsigned before = acquired;

    if (by_handle && !by_cancel) {
        int path_only = openat(AT_FDCWD, path, O_PATH | O_CLOEXEC);
        assert(path_only >= 0);
        reject(open, owner, &cancel, -1);
        reject(open, owner, &cancel, writable);
        reject(open, owner, &cancel, path_only);
        reject(open, owner, &cancel, gate[0]);
        assert(fcntl(writable, F_GETFD) >= 0 && fcntl(gate[0], F_GETFD) >= 0);
        assert(close(path_only) == 0);
    }
    assert(close(writable) == 0);

    void *stream = NULL;
    if (by_handle) {
        // The original path no longer exists; the handoff retains the opened object.
        assert(unlink(path) == 0);
        assert(open(owner, readable, &cancel, &stream) == RPTADV_MEDIA_OK);
        assert(fcntl(readable, F_GETFD) >= 0); // borrowed: caller still owns it
    } else {
        assert(api->open_file(owner, path, &cancel, &stream) == RPTADV_MEDIA_OK);
        assert(unlink(path) == 0);
    }
    assert(stream && acquired == before + 1 && released == before);
    assert(close(readable) == 0 && close(gate[0]) == 0);

    float pcm[8] = {0};
    struct rptadv_media_step event = next(api, stream, &cancel, pcm);
    assert(event.kind == RPTADV_MEDIA_STEP_FORMAT_READY && event.sample_rate_hz == 22050);
    event = next(api, stream, &cancel, pcm);
    // The second sample and EOF cannot exist before the fixture gate is released.
    assert(event.kind == RPTADV_MEDIA_STEP_SAMPLES && event.samples == 1 && pcm[0] == 0.25f);
    if (by_cancel) {
        is_cancelled = true;
        assert(api->step_stream(stream, &cancel, pcm, 8, &event) == RPTADV_MEDIA_CANCELLED);
        assert(event.kind == RPTADV_MEDIA_STEP_PENDING && event.samples == 0);
    } else {
        assert(write(gate[1], "+", 1) == 1);
        event = next(api, stream, &cancel, pcm);
        assert(event.kind == RPTADV_MEDIA_STEP_SAMPLES && event.samples == 1 && pcm[0] == -0.25f);
        assert(next(api, stream, &cancel, pcm).kind == RPTADV_MEDIA_STEP_EOF);
    }
    api->close_stream(stream);
    assert(released == before + 1);
    assert(close(gate[1]) == 0);
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "-nostdin")) {
        return decoder();
    }
    assert(argc == 2 && argv[0][0] == '/');
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    assert(library);
    const struct rptadv_file_descriptor *(*descriptor)(void);
    *(void **)(&descriptor) = dlsym(library, "rptadv_file_adapter_descriptor");
    assert(descriptor);
    const struct rptadv_file_descriptor *api = descriptor();
    assert(api && api->struct_size == sizeof(*api) && api->abi_version == RPTADV_MEDIA_ABI_VERSION);
    assert(api->open_file && api->step_stream && api->close_stream);
    open_fd fd_open;
    *(void **)(&fd_open) = dlsym(library, "rptadv_file_adapter_open_readonly_fd_v1");
    if (!fd_open) {
        fputs("RED: old adapter lacks its named read-only FD capability\n", stderr);
        return 77;
    }
    struct rptadv_media_config config = {
        sizeof(config), RPTADV_MEDIA_ABI_VERSION, argv[0], 30000, acquire, release};
    void *owner = NULL;
    assert(api->create(&config, &owner) == RPTADV_MEDIA_OK && owner);
    exercise(api, fd_open, owner, true, false);
    exercise(api, fd_open, owner, true, true);
    exercise(api, fd_open, owner, false, false); // existing path ABI, same decoder
    api->destroy(owner);
    puts("PASS: borrowed ordinary FD and existing path ABI stream before EOF and reap");
    return 0;
}
