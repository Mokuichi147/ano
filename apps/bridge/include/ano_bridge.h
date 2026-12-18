// ano inside the iOS app. Strings are UTF-8. See apps/bridge/src/app.rs.
#ifndef ANO_BRIDGE_H
#define ANO_BRIDGE_H

// Start ano with {"container", "workspace", "config", "sessions",
// "environment": {name: value}} and show the app's screens. Call it from the
// main thread; it does not return.
void ano_main(const char *options_json);

// Report to the screens what the Swift side does: {"event": ...}. Any thread.
// The screens call the Swift side through ano_native_call, which the app
// defines: char *ano_native_call(const char *call_json), answered with a
// string from strdup.
void ano_native_event(const char *event_json);

#endif
