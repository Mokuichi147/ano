// ano inside the app. Strings are UTF-8. See apps/ios/bridge/src/lib.rs.
#ifndef ANO_BRIDGE_H
#define ANO_BRIDGE_H

#include <stddef.h>
#include <stdint.h>

// What a response callback receives, in this order: one HEAD, any number of
// BODY, and one END. ERROR ends a response that has no HEAD. Exactly one END
// or ERROR arrives for every request, also after ano_cancel, and nothing
// follows it.
#define ANO_HEAD 0  // status, and the headers as a JSON object
#define ANO_BODY 1  // the next bytes of the body
#define ANO_END 2
#define ANO_ERROR 3 // the message

// Called on a thread of ano's. `data` is valid only during the call.
typedef void (*ano_callback)(void *context, int32_t kind, int32_t status,
                             const uint8_t *data, size_t length);

// Start ano with {"container", "workspace", "config", "sessions",
// "environment": {name: value}}, or start it again with other values, which
// ends running turns. Returns NULL, or what went wrong, to be freed with
// ano_string_free. Blocks; call it off the main thread.
char *ano_start(const char *options_json);

// Send a request to ano's web API. `headers_json` is an object of strings, or
// NULL. Returns a number for ano_cancel.
uint64_t ano_request(const char *method, const char *path,
                     const char *headers_json, const uint8_t *body,
                     size_t length, void *context, ano_callback callback);

// Stop receiving a response. Its END still arrives.
void ano_cancel(uint64_t request);

void ano_string_free(char *string);

// Start ano with `options_json` (as ano_start) and show the app's screens.
// Call it from the main thread; it does not return.
void ano_main(const char *options_json);

// Report to the screens what the Swift side does: {"event": ...}. Any thread.
// The screens call the Swift side through ano_native_call, which the app
// defines: char *ano_native_call(const char *call_json), answered with a
// string from strdup.
void ano_native_event(const char *event_json);

#endif
