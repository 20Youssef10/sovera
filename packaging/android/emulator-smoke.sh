#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Emulator tree/label/TTI/PSS smoke for the android-ui job.
# Kept as a file because android-emulator-runner executes each
# `script:` line in a separate shell, so state would not persist.

set -euo pipefail
apk=$(find android-apks -type f -name '*x86_64*.apk' | head -n1)
test -n "$apk" || { echo "x86_64 APK not found"; exit 1; }
adb install -r "$apk"
adb logcat -c || true

# Launcher component: com.exapps.sovera/android.app.NativeActivity
# (plain framework NativeActivity; fully qualified, no leading dot).
start_out=$(adb shell am start -W -n "$SOVERA_ANDROID_ACTIVITY" 2>&1) || start_out=""
if [ -z "$start_out" ]; then
  echo "am start with $SOVERA_ANDROID_ACTIVITY failed; using launcher intent"
  adb shell monkey -p "$SOVERA_ANDROID_PACKAGE" -c android.intent.category.LAUNCHER 1
  start_out=$(adb shell am start -W -n "$SOVERA_ANDROID_ACTIVITY" 2>&1) || true
fi
printf '%s\n' "$start_out"
sleep 6
adb logcat -d -v brief > sovera-logcat.txt || true

adb shell screencap -p /sdcard/sovera-ui.png
adb pull /sdcard/sovera-ui.png sovera-ui.png
adb shell uiautomator dump /sdcard/sovera-tree.xml
adb pull /sdcard/sovera-tree.xml sovera-tree.xml

# Tree/label/role assertions only. UIAutomator exposes authored
# labels via text/content-desc and roles via class attributes.
test -s sovera-tree.xml
grep -q '<node' sovera-tree.xml
label_hits=0
for label in "File list" "Search" "Status bar" "Files"; do
  if grep -Eq "content-desc=\"$label\"|text=\"$label\"" sovera-tree.xml; then
    label_hits=$((label_hits + 1))
  fi
done
test "$label_hits" -ge 2 || { echo "expected >=2 authored a11y labels, got $label_hits"; exit 1; }
grep -q 'class="' sovera-tree.xml || { echo "no role/class attributes in a11y tree"; exit 1; }
echo "Tree/label/role smoke passed. Spoken TalkBack output is NOT verified in CI."

# TTI sample: am start -W TotalTime (emulator proxy, not first-frame
# hardware evidence). PSS sample: dumpsys meminfo.
tti_ms=$(printf '%s\n' "$start_out" | sed -n 's/.*TotalTime:[[:space:]]*\([0-9][0-9]*\).*/\1/p' | head -n1)
# dumpsys emits "TOTAL PSS: 12345K"; strip the K suffix at source so
# the budget harness receives a number, not a string like "12345K".
pss_kb=$(adb shell dumpsys meminfo "$SOVERA_ANDROID_PACKAGE" | tr -d ',' | awk '/TOTAL PSS:/ {gsub(/K$/, "", $3); print $3; exit}')
python3 - "$tti_ms" "$pss_kb" <<'PY'
import json, sys

def number(raw, divisor=1.0):
    try:
        return round(float(raw) / divisor, 1)
    except (TypeError, ValueError):
        return None

data = {
    "note": "Emulator smoke sample — NOT device-farm evidence (docs/m4-acceptance.md §3).",
    "budgets": [
        {"budget": "P-G2", "unit": "ms", "p95": number(sys.argv[1]), "target": 600,
         "device": {"model": "emulator-x86_64", "thermal_profile": "not-frozen"}},
        {"budget": "P-M3", "unit": "MB", "p95": number(sys.argv[2], 1024), "target": 300,
         "device": {"model": "emulator-x86_64", "thermal_profile": "not-frozen"}},
    ],
}
with open("mobile-results.json", "w", encoding="utf-8") as fh:
    json.dump(data, fh, indent=2)
PY
