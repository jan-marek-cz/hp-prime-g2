// MicroPython configuration for hp-prime-g2. Used for generating the files in
// `micropython/` (see `regenerate.sh`) and for compiling them.

#include <stdint.h>

// Common embed port settings, with our own <alloca.h> from `include/`.
#include <port/mpconfigport_common.h>

#define MICROPY_CONFIG_ROM_LEVEL (MICROPY_CONFIG_ROM_LEVEL_BASIC_FEATURES)

#define MICROPY_ENABLE_COMPILER (1)
#define MICROPY_ENABLE_GC (1)
#define MICROPY_PY_GC (1)
#define MICROPY_ERROR_REPORTING (MICROPY_ERROR_REPORTING_DETAILED)

// Numbers: integers of any size, and 64-bit floats.
#define MICROPY_LONGINT_IMPL (MICROPY_LONGINT_IMPL_MPZ)
#define MICROPY_FLOAT_IMPL (MICROPY_FLOAT_IMPL_DOUBLE)
#define MICROPY_PY_MATH (1)
#define MICROPY_PY_BUILTINS_COMPLEX (0)

// There are no files: `import` finds only the built-in modules.
#define MICROPY_ENABLE_EXTERNAL_IMPORT (0)

#define MICROPY_PY_FSTRINGS (1)
#define MICROPY_PY_BUILTINS_STR_UNICODE (1)

// Not part of the embed package: these modules live in extmod/.
#define MICROPY_PY_SYS (0)
#define MICROPY_PY_TIME (0)
#define MICROPY_PY_RANDOM (0)
#define MICROPY_PY_JSON (0)
#define MICROPY_PY_RE (0)
#define MICROPY_PY_IO (0)
#define MICROPY_PY_OS (0)
#define MICROPY_PY_SELECT (0)
#define MICROPY_PY_STRUCT (0)
#define MICROPY_PY_BINASCII (0)
#define MICROPY_PY_HASHLIB (0)
#define MICROPY_PY_HEAPQ (0)
#define MICROPY_PY_PLATFORM (0)
#define MICROPY_PY_DEFLATE (0)
#define MICROPY_PY_ERRNO (0)
#define MICROPY_PY_UCTYPES (0)
#define MICROPY_PY_ASYNCIO (0)
#define MICROPY_PY_THREAD (0)
#define MICROPY_PY_MACHINE (0)

// Esc stops a running program with KeyboardInterrupt, and a too deep recursion
// raises RuntimeError instead of overflowing the stack.
#define MICROPY_KBD_EXCEPTION (1)
// For micropython.kbd_intr(); it changes nothing, see mod.rs.
void mp_hal_set_interrupt_char(int c);
#define MICROPY_ENABLE_SCHEDULER (1)
#define MICROPY_STACK_CHECK (1)

// Every 1000 steps of the interpreter: feed the watchdog, look at the Esc key.
void hp_prime_g2_python_poll(void);
#define MICROPY_VM_HOOK_COUNT (1000)
#define MICROPY_VM_HOOK_INIT static unsigned int vm_hook_divisor = MICROPY_VM_HOOK_COUNT;
#define MICROPY_VM_HOOK_POLL \
    if (--vm_hook_divisor == 0) { \
        vm_hook_divisor = MICROPY_VM_HOOK_COUNT; \
        hp_prime_g2_python_poll(); \
    }
#define MICROPY_VM_HOOK_LOOP MICROPY_VM_HOOK_POLL
#define MICROPY_VM_HOOK_RETURN MICROPY_VM_HOOK_POLL

// The C stack is the program's normal stack.
#define MICROPY_STACK_CHECK_MARGIN (8 * 1024)
