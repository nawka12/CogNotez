#!/bin/bash
# Usage: shot.sh OUT.png WAIT_SECONDS CMD... — runs CMD in a headless nested KWin and screenshots it.
out=$1; wait=$2; shift 2
exec dbus-run-session 2>/dev/null -- bash -c '
  out=$1; wait=$2; shift 2
  kwin_wayland --virtual --width 1440 --height 900 --socket cogshot-$$ --no-lockscreen >/dev/null 2>&1 &
  kw=$!
  for i in $(seq 50); do [ -S "$XDG_RUNTIME_DIR/cogshot-$$" ] && break; sleep 0.1; done
  WAYLAND_DISPLAY=cogshot-$$ "$@" > "${out%.png}.app.log" 2>&1 &
  app=$!
  sleep "$wait"
  WAYLAND_DISPLAY=cogshot-$$ spectacle -b -n -f -o "$out" >/dev/null 2>&1
  kill $app $kw 2>/dev/null; sleep 0.5; pkill -9 -P $$ 2>/dev/null
  ls -la "$out"
' _ "$out" "$wait" "$@"
