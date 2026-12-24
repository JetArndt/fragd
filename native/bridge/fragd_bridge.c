#include "fragd_bridge.h"
#include "fragd_ffi.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#include <windows.h>
typedef CRITICAL_SECTION bridge_mutex;
static void mutex_init(bridge_mutex *m) { InitializeCriticalSection(m); }
static void mutex_destroy(bridge_mutex *m) { DeleteCriticalSection(m); }
static void mutex_lock(bridge_mutex *m) { EnterCriticalSection(m); }
static void mutex_unlock(bridge_mutex *m) { LeaveCriticalSection(m); }
#else
#include <pthread.h>
typedef pthread_mutex_t bridge_mutex;
static void mutex_init(bridge_mutex *m) { pthread_mutex_init(m, NULL); }
static void mutex_destroy(bridge_mutex *m) { pthread_mutex_destroy(m); }
static void mutex_lock(bridge_mutex *m) { pthread_mutex_lock(m); }
static void mutex_unlock(bridge_mutex *m) { pthread_mutex_unlock(m); }
#endif

#define FRAGD_MAX_QUEUED_EVENTS 4096
#define FRAGD_DEFAULT_EVENT "{\"type\":\"changed\"}"

typedef struct event_node {
    char *json;
    struct event_node *next;
} event_node;

struct fragd_bridge {
    FragdHandle *core;
    bridge_mutex lock;
    event_node *head;
    event_node *tail;
    size_t count;
};

static char *string_duplicate(const char *text) {
    size_t length;
    char *copy;
    if (text == NULL) {
        return NULL;
    }
    length = strlen(text);
    copy = (char *)malloc(length + 1);
    if (copy != NULL) {
        memcpy(copy, text, length + 1);
    }
    return copy;
}

/* Called by the Rust engine from its own thread. Must not block. */
static void bridge_on_event(void *user_data, const char *event_json) {
    fragd_bridge *bridge = (fragd_bridge *)user_data;
    event_node *node;
    char *copy;

    if (bridge == NULL) {
        return;
    }
    copy = string_duplicate(event_json != NULL ? event_json : FRAGD_DEFAULT_EVENT);
    if (copy == NULL) {
        return;
    }
    node = (event_node *)malloc(sizeof(*node));
    if (node == NULL) {
        free(copy);
        return;
    }
    node->json = copy;
    node->next = NULL;

    mutex_lock(&bridge->lock);
    /* Never let a stalled UI grow memory without bound: drop the oldest hint. */
    if (bridge->count >= FRAGD_MAX_QUEUED_EVENTS && bridge->head != NULL) {
        event_node *old = bridge->head;
        bridge->head = old->next;
        if (bridge->head == NULL) {
            bridge->tail = NULL;
        }
        bridge->count--;
        free(old->json);
        free(old);
    }
    if (bridge->tail != NULL) {
        bridge->tail->next = node;
    } else {
        bridge->head = node;
    }
    bridge->tail = node;
    bridge->count++;
    mutex_unlock(&bridge->lock);
}

fragd_bridge *fragd_bridge_create(const char *config_json) {
    fragd_bridge *bridge = (fragd_bridge *)calloc(1, sizeof(*bridge));
    if (bridge == NULL) {
        return NULL;
    }
    mutex_init(&bridge->lock);
    bridge->core = fragd_create(config_json, bridge_on_event, bridge);
    if (bridge->core == NULL) {
        mutex_destroy(&bridge->lock);
        free(bridge);
        return NULL;
    }
    return bridge;
}

void fragd_bridge_destroy(fragd_bridge *bridge) {
    event_node *node;
    if (bridge == NULL) {
        return;
    }
    /* Destroying the core joins the engine thread first, so no callback can
       race with freeing the queue below. */
    fragd_destroy(bridge->core);
    bridge->core = NULL;
    node = bridge->head;
    while (node != NULL) {
        event_node *next = node->next;
        free(node->json);
        free(node);
        node = next;
    }
    mutex_destroy(&bridge->lock);
    free(bridge);
}

char *fragd_bridge_command(fragd_bridge *bridge, const char *command_json) {
    char *rust_reply;
    char *copy;
    if (bridge == NULL || bridge->core == NULL) {
        return string_duplicate("{\"ok\":false,\"error\":\"bridge is not running\"}");
    }
    /* The Rust library allocates with its own allocator, so copy the reply
       into C memory that the host can release with fragd_bridge_free_string(). */
    rust_reply = fragd_command(bridge->core, command_json);
    if (rust_reply == NULL) {
        return string_duplicate("{\"ok\":false,\"error\":\"engine returned no reply\"}");
    }
    copy = string_duplicate(rust_reply);
    fragd_string_free(rust_reply);
    return copy;
}

char *fragd_bridge_pending_requests(fragd_bridge *bridge) {
    char *rust_text;
    char *copy;
    if (bridge == NULL || bridge->core == NULL) {
        return string_duplicate("");
    }
    rust_text = fragd_pending_requests(bridge->core);
    if (rust_text == NULL) {
        return string_duplicate("");
    }
    copy = string_duplicate(rust_text);
    fragd_string_free(rust_text);
    return copy;
}

char *fragd_bridge_poll(fragd_bridge *bridge, size_t max_events) {
    event_node *drained_head = NULL;
    event_node *drained_tail = NULL;
    event_node *node;
    size_t drained = 0;
    size_t total = 2; /* "[" + "]" + NUL */
    char *out;
    char *cursor;

    if (bridge == NULL) {
        return string_duplicate("[]");
    }

    mutex_lock(&bridge->lock);
    while (drained < max_events && bridge->head != NULL) {
        node = bridge->head;
        bridge->head = node->next;
        if (bridge->head == NULL) {
            bridge->tail = NULL;
        }
        bridge->count--;
        node->next = NULL;
        if (drained_tail != NULL) {
            drained_tail->next = node;
        } else {
            drained_head = node;
        }
        drained_tail = node;
        drained++;
        total += strlen(node->json) + 1;
    }
    mutex_unlock(&bridge->lock);

    out = (char *)malloc(total);
    if (out == NULL) {
        /* Free what we drained so events do not leak. */
        node = drained_head;
        while (node != NULL) {
            event_node *next = node->next;
            free(node->json);
            free(node);
            node = next;
        }
        return NULL;
    }

    cursor = out;
    *cursor++ = '[';
    node = drained_head;
    while (node != NULL) {
        event_node *next = node->next;
        size_t length = strlen(node->json);
        if (node != drained_head) {
            *cursor++ = ',';
        }
        memcpy(cursor, node->json, length);
        cursor += length;
        free(node->json);
        free(node);
        node = next;
    }
    *cursor++ = ']';
    *cursor = '\0';
    return out;
}

void fragd_bridge_free_string(char *text) {
    free(text);
}
