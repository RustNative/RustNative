/* A C host that misuses the ABI on purpose (Task 4.4, L5d.4 and L5d.7):
   double destroy, use after destroy, a stale or made-up handle, a null
   out-pointer, a call and a free from a thread that does not own the
   instance, and an event handler that reads the instance that raised it.
   Every misuse must be a status code, never a crash; on Linux it runs
   under AddressSanitizer and UndefinedBehaviorSanitizer. Exits 0 when
   every expectation holds. */
#include <stdio.h>
#include "counter.h"
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#else
#include <pthread.h>
#endif

static counter_Counter shared = 0;
static int32_t handler_read = -1;
static int32_t other_increment = -1;
static int32_t other_free = -1;

static void on_changed(void* context, uint32_t count) {
    char* label = NULL;
    (void)context;
    (void)count;
    handler_read = counter_Counter_label(shared, &label);
    counter_string_free(label);
}

#ifdef _WIN32
static DWORD WINAPI other_thread(LPVOID unused) {
#else
static void* other_thread(void* unused) {
#endif
    uint32_t count = 0;
    (void)unused;
    other_increment = counter_Counter_increment(shared, &count);
    other_free = counter_Counter_free(shared);
    return 0;
}

static int run_other_thread(void) {
#ifdef _WIN32
    HANDLE thread = CreateThread(NULL, 0, other_thread, NULL, 0, NULL);
    if (thread == NULL) return 0;
    WaitForSingleObject(thread, INFINITE);
    CloseHandle(thread);
    return 1;
#else
    pthread_t thread;
    if (pthread_create(&thread, NULL, other_thread, NULL) != 0) return 0;
    return pthread_join(thread, NULL) == 0;
#endif
}

#define EXPECT(condition)                                                  \
    do {                                                                   \
        if (!(condition)) {                                                \
            fprintf(stderr, "failed: %s (%s)\n", #condition,               \
                    counter_last_error());                                 \
            return 1;                                                      \
        }                                                                  \
    } while (0)

int main(void) {
    counter_Counter counter = 0;
    uint32_t count = 0;
    char* label = NULL;

    EXPECT(counter_Counter_new(1, &counter) == COUNTER_OK);
    EXPECT(counter_Counter_free(counter) == COUNTER_OK);
    EXPECT(counter_Counter_free(counter) == COUNTER_INVALID_HANDLE);
    EXPECT(counter_Counter_increment(counter, &count) == COUNTER_INVALID_HANDLE);
    EXPECT(counter_Counter_label(counter, &label) == COUNTER_INVALID_HANDLE && label == NULL);
    EXPECT(counter_Counter_free(0) == COUNTER_INVALID_HANDLE);
    EXPECT(counter_Counter_increment(123456789, &count) == COUNTER_INVALID_HANDLE);

    /* A handler runs after the call that raised it, so it may read. */
    EXPECT(counter_Counter_new(1, &shared) == COUNTER_OK);
    EXPECT(counter_Counter_on_changed(shared, on_changed, NULL) == COUNTER_OK);
    EXPECT(counter_Counter_increment(shared, &count) == COUNTER_OK && count == 2);
    EXPECT(handler_read == COUNTER_OK);
    EXPECT(counter_Counter_off_changed(shared, on_changed, NULL) == COUNTER_OK);
    EXPECT(counter_Counter_off_changed(shared, on_changed, NULL) == COUNTER_INVALID_ARGUMENT);
    EXPECT(counter_Counter_increment(shared, NULL) == COUNTER_INVALID_ARGUMENT);

    /* Another thread may not call, but may free (a finalizer does): the
       handle ends at once and the owner drops the instance. */
    EXPECT(run_other_thread());
    EXPECT(other_increment == COUNTER_WRONG_THREAD);
    EXPECT(other_free == COUNTER_OK);
    EXPECT(counter_Counter_increment(shared, &count) == COUNTER_INVALID_HANDLE);
    printf("ok\n");
    return 0;
}
