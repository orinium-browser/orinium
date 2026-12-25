// The runner replaces testharnessreport.js and installs this listener immediately
// after testharness.js, including for tests that omit the report script.
setup({ output: false, message_events: [] });
var __oriniumWptResult = null;
add_completion_callback(function (tests, status) {
    __oriniumWptResult = JSON.stringify({
        status: status.status,
        message: status.message,
        tests: tests.map(function (t) {
            return [t.name, t.status, t.message];
        })
    });
});
