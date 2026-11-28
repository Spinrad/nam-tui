/*
 * Captures libasound diagnostics instead of letting them write to stderr,
 * which would corrupt the terminal UI.  The callback only receives a formatted
 * message; the Rust side stores it in lock-free telemetry.
 */

#include <stdarg.h>
#include <stdio.h>

#include <alsa/error.h>

typedef void (*nam_alsa_error_callback)(const char *message);

static nam_alsa_error_callback nam_alsa_callback = NULL;

static void nam_alsa_error_handler(const char *file,
                                   int line,
                                   const char *function,
                                   int err,
                                   const char *fmt,
                                   ...)
{
    char buffer[1024];
    va_list ap;

    (void)file;
    (void)line;
    (void)function;
    (void)err;

    if (fmt == NULL) {
        return;
    }

    va_start(ap, fmt);
    vsnprintf(buffer, sizeof(buffer), fmt, ap);
    va_end(ap);

    if (nam_alsa_callback != NULL) {
        nam_alsa_callback(buffer);
    }
}

void nam_alsa_set_error_handler(nam_alsa_error_callback callback)
{
    nam_alsa_callback = callback;
    snd_lib_error_set_handler(callback != NULL ? nam_alsa_error_handler : NULL);
}
