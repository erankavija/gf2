/* Replaces the clients' clock: the first timed call takes 150 ms, later ones 60 ms. */
#include <stdio.h>
#include <time.h>
static unsigned readings;
static long nanoseconds;
int __wrap_clock_gettime(clockid_t clock, struct timespec *out) {
    (void)clock;
    if (readings++ % 2)
        nanoseconds += readings == 2 ? 150000000 : 60000000;
    *out = (struct timespec){.tv_sec = nanoseconds / 1000000000, .tv_nsec = nanoseconds % 1000000000};
    return 0;
}
__attribute__((destructor)) static void report(void) { fprintf(stderr, "timed calls %u\n", readings / 2); }
