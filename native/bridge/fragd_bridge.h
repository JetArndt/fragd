/*
 * FRAGD native bridge.
 *
 * A small, GUI-agnostic C layer between native hosts and the Rust core:
 *  - turns asynchronous engine notifications into a thread-safe event queue,
 *  - lets the UI poll ("drain") change notifications without blocking,
 *  - owns the ABI and memory boundary to the Rust library.
 *
 * All JSON strings are UTF-8.
 */
#ifndef FRAGD_BRIDGE_H
#define FRAGD_BRIDGE_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct fragd_bridge fragd_bridge;

/* Create the engine. Returns NULL when the identity or configuration is invalid. */
fragd_bridge *fragd_bridge_create(const char *config_json);

/* Stop the engine thread and release the bridge. */
void fragd_bridge_destroy(fragd_bridge *bridge);

/*
 * Send a JSON command to the engine and return an allocated JSON reply
 * (for example {"ok":true} or {"ok":true,"state":{...}}).
 * Release the reply with fragd_bridge_free_string().
 */
char *fragd_bridge_command(fragd_bridge *bridge, const char *command_json);

/*
 * Drain up to max_events queued change notifications and return a JSON array
 * of event strings/objects (currently objects such as {"type":"changed"}).
 * Release the result with fragd_bridge_free_string().
 */
char *fragd_bridge_poll(fragd_bridge *bridge, size_t max_events);

/*
 * Native notification helper: returns TAB/newline separated records for every
 * incoming request waiting for local approval (blank line between requests).
 * Format per request:
 *   id \t sender_code \t sender_name \t total_bytes \t file_count \n
 *   file_name \t file_size \n ...
 * Returns an empty string when nothing is pending, or NULL on allocation failure.
 * Release with fragd_bridge_free_string().
 */
char *fragd_bridge_pending_requests(fragd_bridge *bridge);

void fragd_bridge_free_string(char *text);

#ifdef __cplusplus
}
#endif

#endif /* FRAGD_BRIDGE_H */
