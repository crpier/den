# Fixture executed by the Pi RPC worker test; no user configuration or secrets.
set -eu

expect() {
    IFS= read -r reply || exit 2
    for fragment do
        case $reply in
            *"$fragment"*) ;;
            *) printf 'Expected %s in %s\n' "$fragment" "$reply" >&2; exit 3 ;;
        esac
    done
}

expect '"type":"get_messages"'
printf '%s\n' '{"type":"response","id":"history","success":true,"data":{"messages":[]}}'
expect '"type":"get_state"'
printf '%s\n' \
    '{"type":"response","id":"state","success":true,"data":{"isStreaming":true}}' \
    '{"type":"extension_ui_request","id":"notice","method":"notify","notifyType":"warning","message":"mock notice"}' \
    '{"type":"extension_ui_request","id":"status","method":"setStatus","statusKey":"mock","statusText":"working"}' \
    '{"type":"extension_ui_request","id":"clear","method":"setStatus","statusKey":"mock"}' \
    '{"type":"auto_retry_start","attempt":1,"maxAttempts":3,"delayMs":1000,"errorMessage":"overloaded"}' \
    '{"type":"auto_retry_end","success":false,"attempt":3,"finalError":"unavailable"}' \
    '{"type":"extension_ui_request","id":"select","method":"select","title":"Choose","options":["first","second\nline"]}'
expect '"type":"extension_ui_response"' '"id":"select"' '"value":"second\nline"'
printf '%s\n' '{"type":"extension_ui_request","id":"confirm","method":"confirm","title":"Confirm","message":"details"}'
expect '"type":"extension_ui_response"' '"id":"confirm"' '"confirmed":false'
printf '%s\n' '{"type":"extension_ui_request","id":"input","method":"input","title":"Input","placeholder":"hint"}'
expect '"type":"extension_ui_response"' '"id":"input"' '"value":""'
printf '%s\n' '{"type":"extension_ui_request","id":"editor","method":"editor","title":"Edit","prefill":"a\nb"}'
expect '"type":"extension_ui_response"' '"id":"editor"' '"value":"one\ntwo\n"'
printf '%s\n' '{"type":"extension_ui_request","id":"short","method":"confirm","title":"Expires","timeout":25}'
expect '"type":"extension_ui_response"' '"id":"short"' '"cancelled":true'
printf '%s\n' '{"type":"extension_ui_request","id":"last","method":"editor","title":"Cancel"}'
expect '"type":"extension_ui_response"' '"id":"last"' '"cancelled":true'
if IFS= read -r reply; then printf 'Unexpected RPC: %s\n' "$reply" >&2; exit 4; fi
