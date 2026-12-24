/* A C host: an existing native application adopting a Rust Native model
   through the generated header (`rustnative bindgen counter.ril --lang c`).
   Exits 0 when every expectation holds. */
#include <stdio.h>
#include <string.h>
#include "counter.h"

static uint32_t last_changed = 0;
static int changes = 0;

static void on_changed(void* context, uint32_t count) {
    (void)context;
    last_changed = count;
    changes++;
}

#define EXPECT(condition)                                                  \
    do {                                                                   \
        if (!(condition)) {                                                \
            fprintf(stderr, "failed: %s (%s)\n", #condition,               \
                    rn_counter_last_error());                                  \
            return 1;                                                      \
        }                                                                  \
    } while (0)

int main(void) {
    rn_counter_Counter counter = 0;
    uint32_t count = 0;
    char* label = NULL;

    EXPECT(rn_counter_Counter_new(40, &counter) == RN_COUNTER_OK);
    EXPECT(rn_counter_Counter_on_changed(counter, on_changed, NULL) == RN_COUNTER_OK);
    EXPECT(rn_counter_Counter_increment(counter, &count) == RN_COUNTER_OK);
    EXPECT(rn_counter_Counter_increment(counter, &count) == RN_COUNTER_OK);
    EXPECT(count == 42);
    EXPECT(changes == 2 && last_changed == 42);

    EXPECT(rn_counter_Counter_rename(counter, "Tally") == RN_COUNTER_OK);
    EXPECT(rn_counter_Counter_label(counter, &label) == RN_COUNTER_OK);
    EXPECT(strcmp(label, "Tally: 42") == 0);
    rn_counter_string_free(label);

    /* Failures are status codes with a message, never a crash. */
    EXPECT(rn_counter_Counter_rename(counter, NULL) == RN_COUNTER_INVALID_ARGUMENT);
    EXPECT(strstr(rn_counter_last_error(), "null") != NULL);

    EXPECT(rn_counter_Counter_free(counter) == RN_COUNTER_OK);
    EXPECT(rn_counter_Counter_increment(counter, &count) == RN_COUNTER_INVALID_HANDLE);
    printf("ok\n");
    return 0;
}
