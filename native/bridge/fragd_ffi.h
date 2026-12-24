/*
 * C ABI of the FRAGD Rust core library (fragd_core.dll / .so / .dylib).
 * This header is owned by FRAGD and must stay in sync with crates/fragd-ffi.
 */
#ifndef FRAGD_FFI_H
#define FRAGD_FFI_H

#ifdef __cplusplus
extern "C" {
#endif

typedef struct FragdHandle FragdHandle;

/* Invoked from an engine thread. The string is only valid during the call. */
typedef void (*fragd_event_callback)(void *user_data, const char *event_json);

FragdHandle *fragd_create(const char *config_json,
                          fragd_event_callback callback,
                          void *user_data);
char *fragd_command(FragdHandle *handle, const char *command_json);
char *fragd_pending_requests(FragdHandle *handle);
void fragd_string_free(char *text);
void fragd_destroy(FragdHandle *handle);
const char *fragd_version(void);

#ifdef __cplusplus
}
#endif

#endif /* FRAGD_FFI_H */
