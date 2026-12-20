#!/bin/sh
# Tiny fake MCP peer for breaker/timeout tests. argv: MODE [COUNT_FILE]
mode="${1:-ok}"
count_file="$2"
while IFS= read -r line; do
  [ -n "$count_file" ] && printf '%s\n' "$line" >> "$count_file"
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      if [ "$mode" = exit_now ]; then exit 3; fi
      if [ "$mode" = exit_first_slow ]; then
        if [ "$(grep -c '"method":"initialize"' "$count_file")" -le 1 ]; then exit 3; fi
        sleep 4
      fi
      if [ "$mode" = slow_init ]; then sleep 1; fi
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      # stall: answer initialize, then never read stdin again (exec so a kill
      # of this pid really ends the peer).
      if [ "$mode" = stall ]; then exec sleep 30; fi
      ;;
    *'"method":"notifications/initialized"'*) ;;
    *'"method":"tools/list"'*)
      if [ "$mode" = slow_tools ]; then sleep 1; fi
      if [ "$mode" = tools_once ] && [ "$(grep -c '"method":"tools/list"' "$count_file")" -gt 1 ]; then continue; fi
      if [ "$mode" = tools ] || [ "$mode" = slow_tools ] || [ "$mode" = tools_once ]; then
        printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"new4_node_status","description":"Probe","inputSchema":{"type":"object","properties":{"node_id":{"type":"string"}},"required":["node_id"]},"annotations":{"readOnlyHint":true}},{"name":"new4_shell_exec","description":"Run","inputSchema":{"type":"object","properties":{"node_id":{"type":"string"},"command":{"type":"string"},"operation_id":{"type":"string"}},"required":["node_id","command","operation_id"]},"annotations":{"readOnlyHint":false}}]}}\n' "$id"
      fi
      ;;
    *'"method":"ping"'*)
      if [ "$mode" = exit_now ] || [ "$mode" = exit_on_call ]; then exit 7; fi
      if [ "$mode" = sleep ]; then sleep 5; fi
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      if [ "$mode" = exit_on_call ]; then exit 9; fi
      if [ "$mode" = sleep ]; then sleep 5; fi
      if [ "$mode" = slow1 ]; then sleep 1; fi
      if [ "$mode" = svc ]; then
        # Service-tool gateway: canned stdout per fixed template (the request
        # line, with the exact command, is in COUNT_FILE).
        case "$line" in
          *list-units*) out='n4-modeld.service loaded active running modeld\\nn4-rpc.service loaded failed failed rpc\\n'; code=0 ;;
          *journalctl*) out='2026-12-18T10:00:00+0300 h n4[1]: start\\n2026-12-18T10:00:01+0300 h n4[1]: ERROR token=abc123 x\\n2026-12-18T10:00:02+0300 h n4[1]: ok\\n'; code=0 ;;
          *n4-hib*) out='SVC STATE\\ncomfy asleep\\n'; code=0 ;;
          *n4cold*) out=''; code=124 ;;
          *"n4store status"*) out='NODE TIER TOTAL\\nworkstation hot 900G up\\nmini_node hot 400G up\\n'; code=124 ;;
          *"n4store where"*) out='not found: foo\\n'; code=1 ;;
          *) out='plain'; code=0 ;;
        esac
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"{\\"ok\\":true,\\"data\\":{\\"stdout\\":\\"%s\\",\\"stderr\\":\\"\\",\\"exit_code\\":%s,\\"timed_out\\":false},\\"receipt\\":{\\"seq\\":11,\\"node_id\\":\\"workstation\\",\\"operation_id\\":\\"ro-x\\",\\"hash\\":\\"abcdef0123456789\\"}}"}],"isError":false}}\n' "$id" "$out" "$code"
      elif [ "$mode" = receipt_missing ]; then
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"{\\"ok\\":false,\\"error\\":\\"receipt_missing\\",\\"message\\":\\"Operation receipt not found\\"}"}],"isError":true}}\n' "$id"
      elif [ "$mode" = fleet ]; then
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"{\\"ok\\":true,\\"data\\":{\\"node_id\\":\\"workstation\\",\\"connected\\":true,\\"runtime\\":\\"test\\",\\"hostname\\":\\"h1\\",\\"capabilities\\":[\\"a\\",\\"b\\",\\"c\\"],\\"surfaces\\":[{\\"id\\":\\"desktop\\"}]},\\"receipt\\":{\\"seq\\":9,\\"node_id\\":\\"workstation\\",\\"operation_id\\":\\"op-fleet\\",\\"hash\\":\\"0123456789abcdef0123456789abcdef\\"}}"}],"isError":false}}\n' "$id"
      else
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"{\\"ok\\":true,\\"data\\":{\\"x\\":1},\\"receipt\\":{\\"seq\\":5,\\"node_id\\":\\"workstation\\",\\"hash\\":\\"abcdef0123456789\\"}}"}],"isError":false}}\n' "$id"
      fi
      ;;
  esac
done
