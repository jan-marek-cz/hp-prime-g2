// The few C library functions MicroPython needs that Rust does not provide.
// Rust's compiler-builtins has memcpy, memmove, memset and memcmp. These are
// weak, in case one of them is there too.

#include <stddef.h>
#include <string.h>

__attribute__((weak)) size_t strlen(const char *s) {
    const char *end = s;
    while (*end) {
        end++;
    }
    return end - s;
}

__attribute__((weak)) int strcmp(const char *a, const char *b) {
    while (*a && *a == *b) {
        a++;
        b++;
    }
    return (unsigned char)*a - (unsigned char)*b;
}

__attribute__((weak)) int strncmp(const char *a, const char *b, size_t n) {
    for (; n > 0; a++, b++, n--) {
        if (*a != *b || !*a) {
            return (unsigned char)*a - (unsigned char)*b;
        }
    }
    return 0;
}

__attribute__((weak)) char *strchr(const char *s, int c) {
    for (;; s++) {
        if (*s == (char)c) {
            return (char *)s;
        }
        if (!*s) {
            return NULL;
        }
    }
}

__attribute__((weak)) void *memchr(const void *s, int c, size_t n) {
    const unsigned char *p = s;
    for (; n > 0; p++, n--) {
        if (*p == (unsigned char)c) {
            return (void *)p;
        }
    }
    return NULL;
}
