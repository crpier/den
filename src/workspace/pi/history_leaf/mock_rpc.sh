# Synthetic native RPC wire records; no Pi process, session store or provider.
set -eu
late_id=

while IFS= read -r line; do
    id=${line#*'"id":"'}
    id=${id%%'"'*}
    case $line in
        *'"type":"get_messages"'*)
            printf '%s\n' '{"id":"history","type":"response","command":"get_messages","success":true,"data":{"messages":[]}}'
            ;;
        *'"type":"get_state"'*)
            printf '%s\n' '{"id":"state","type":"response","command":"get_state","success":true,"data":{"isStreaming":true}}'
            ;;
        *'"type":"get_entries"'*)
            case $line in
                *'"since":"disk-tail"'*)
                    printf '%s\n' \
                        '{"type":"message_end","message":{"role":"assistant","content":[{"type":"toolCall","id":"run","name":"read","arguments":{"path":"file.txt"}}]}}' \
                        '{"type":"tool_execution_start","toolCallId":"run","toolName":"read","args":{"path":"file.txt"}}' \
                        '{"type":"tool_execution_update","toolCallId":"run","toolName":"read","partialResult":{"content":[{"type":"text","text":"tool progress"}]}}'
                    printf '{"id":"%s","type":"response","command":"get_entries","success":true,"data":{"entries":[],"leafId":"active-branch"}}\n' "$id"
                    ;;
                *'"since":"bad-cursor"'*)
                    printf '{"id":"%s","type":"response","command":"get_entries","success":false,"error":"Entry not found: bad-cursor"}\n' "$id"
                    ;;
                *'"since":"missing-leaf"'*)
                    printf '{"id":"%s","type":"response","command":"get_entries","success":true,"data":{"entries":[]}}\n' "$id"
                    ;;
                *'"since":"oversized"'*)
                    printf '{"id":"%s","type":"response","command":"get_entries","success":true,"data":{"entries":["' "$id"
                    head -c 16777216 /dev/zero | tr '\000' x
                    printf '"],"leafId":"active-branch"}}\n'
                    ;;
                *'"since":"slow"'*) late_id=$id ;;
                *'"since":"recover"'*)
                    if [ -n "$late_id" ]; then
                        printf '{"id":"%s","type":"response","command":"get_entries","success":true,"data":{"entries":[],"leafId":"stale"}}\n' "$late_id"
                    fi
                    printf '{"id":"%s","type":"response","command":"get_entries","success":true,"data":{"entries":[],"leafId":null}}\n' "$id"
                    ;;
                *) exit 2 ;;
            esac
            ;;
        *) exit 3 ;;
    esac
done
