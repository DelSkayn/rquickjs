/* wasm32-unknown-unknown has no malloc.h: quickjs only needs it for
 * malloc_usable_size, which the vendored wasi-libc's dlmalloc provides. */
#include <stddef.h>

size_t malloc_usable_size(void *ptr);
