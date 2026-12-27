/* A C host that misuses the ABI on purpose (Task 4.4, L5d.4 and L5d.7):
   double destroy, use after destroy, a stale or made-up handle, a null
   out-pointer, a call and a free from a thread that does not own the
   instance, an event handler that reads the instance that raised it, and
   one that removes a later handler or frees the instance before the later
   handler's turn.
   Every misuse must be a status code, never a crash; on Linux and macOS it runs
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

static rn_counter_Counter shared = 0;
static int32_t handler_read = -1;
static int32_t other_increment = -1;
static int32_t other_free = -1;
static int first_frees = 0;
static int32_t first_status = -1;
static int second_ran = 0;

static void on_changed(void* context, uint32_t count) {
    char* label = NULL;
    (void)context;
    (void)count;
    handler_read = rn_counter_Counter_label(shared, &label);
    rn_counter_string_free(label);
}

static void second_changed(void* context, uint32_t count) {
    (void)context;
    (void)count;
    second_ran++;
}

/* Removes the second handler, or frees the instance, before its turn. */
static void first_changed(void* context, uint32_t count) {
    (void)count;
    first_status = first_frees ? rn_counter_Counter_free(shared)
                               : rn_counter_Counter_off_changed(shared, second_changed, context);
}

#ifdef _WIN32
static DWORD WINAPI other_thread(LPVOID unused) {
#else
static void* other_thread(void* unused) {
#endif
    uint32_t count = 0;
    (void)unused;
    other_increment = rn_counter_Counter_increment(shared, &count);
    other_free = rn_counter_Counter_free(shared);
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
                    rn_counter_last_error());                                 \
            return 1;                                                      \
        }                                                                  \
    } while (0)

int main(void) {
    rn_counter_Counter counter = 0;
    uint32_t count = 0;
    char* label = NULL;

    EXPECT(rn_counter_Counter_new(1, &counter) == RN_COUNTER_OK);
    EXPECT(rn_counter_Counter_free(counter) == RN_COUNTER_OK);
    EXPECT(rn_counter_Counter_free(counter) == RN_COUNTER_INVALID_HANDLE);
    EXPECT(rn_counter_Counter_increment(counter, &count) == RN_COUNTER_INVALID_HANDLE);
    EXPECT(rn_counter_Counter_label(counter, &label) == RN_COUNTER_INVALID_HANDLE && label == NULL);
    EXPECT(rn_counter_Counter_free(0) == RN_COUNTER_INVALID_HANDLE);
    EXPECT(rn_counter_Counter_increment(123456789, &count) == RN_COUNTER_INVALID_HANDLE);

    /* A handler runs after the call that raised it, so it may read. */
    EXPECT(rn_counter_Counter_new(1, &shared) == RN_COUNTER_OK);
    EXPECT(rn_counter_Counter_on_changed(shared, on_changed, NULL) == RN_COUNTER_OK);
    EXPECT(rn_counter_Counter_increment(shared, &count) == RN_COUNTER_OK && count == 2);
    EXPECT(handler_read == RN_COUNTER_OK);
    EXPECT(rn_counter_Counter_off_changed(shared, on_changed, NULL) == RN_COUNTER_OK);
    EXPECT(rn_counter_Counter_off_changed(shared, on_changed, NULL) == RN_COUNTER_INVALID_ARGUMENT);
    EXPECT(rn_counter_Counter_increment(shared, NULL) == RN_COUNTER_INVALID_ARGUMENT);

    /* Another thread may not call, but may free (a finalizer does): the
       handle ends at once and the owner drops the instance. */
    EXPECT(run_other_thread());
    EXPECT(other_increment == RN_COUNTER_WRONG_THREAD);
    EXPECT(other_free == RN_COUNTER_OK);
    EXPECT(rn_counter_Counter_increment(shared, &count) == RN_COUNTER_INVALID_HANDLE);

    /* A handler removed, or whose instance is freed, by an earlier handler
       of the same event does not run. */
    for (first_frees = 0; first_frees < 2; first_frees++) {
        first_status = -1;
        second_ran = 0;
        EXPECT(rn_counter_Counter_new(1, &shared) == RN_COUNTER_OK);
        EXPECT(rn_counter_Counter_on_changed(shared, first_changed, NULL) == RN_COUNTER_OK);
        EXPECT(rn_counter_Counter_on_changed(shared, second_changed, NULL) == RN_COUNTER_OK);
        EXPECT(rn_counter_Counter_increment(shared, &count) == RN_COUNTER_OK);
        EXPECT(first_status == RN_COUNTER_OK && second_ran == 0);
        EXPECT(rn_counter_Counter_free(shared) == (first_frees ? RN_COUNTER_INVALID_HANDLE : RN_COUNTER_OK));
    }
    printf("ok\n");
    return 0;
}
