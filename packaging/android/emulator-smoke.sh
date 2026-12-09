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

adb shell uiautomator dump /sdcard/sovera-tree.xml || true
adb pull /sdcard/sovera-tree.xml sovera-tree.xml || true
# The emulator's Pixel Launcher intermittently raises an ANR dialog
# ("Pixel Launcher isn't responding") over the app; uiautomator then dumps
# the dialog window instead of SOVERA. Dismiss it via "Wait" and re-dump.
attempt=0
while grep -q "isn't responding" sovera-tree.xml 2>/dev/null && [ "$attempt" -lt 3 ]; do
  attempt=$((attempt + 1))
  echo "Dismissing launcher ANR dialog (attempt $attempt)"
  adb shell input tap 160 379 || true
  sleep 3
  adb shell uiautomator dump /sdcard/sovera-tree.xml || true
  adb pull /sdcard/sovera-tree.xml sovera-tree.xml || true
done
adb shell screencap -p /sdcard/sovera-ui.png
adb pull /sdcard/sovera-ui.png sovera-ui.png

# Tree/label/role assertions only. UIAutomator exposes the injected
# canonical AccessKit tree (sovera-a11y) via text/content-desc and roles
# via class attributes. Mobile canonical labels are "Files" (list),
# "Tab 1" (tab) and "Ready" (status live region); desktop Slint labels
# are asserted separately by the gui-spike a11y tests.
test -s sovera-tree.xml
grep -q '<node' sovera-tree.xml
grep -Eq 'content-desc="Files"|text="Files"' sovera-tree.xml || { echo "mobile a11y list label 'Files' missing"; exit 1; }
grep -Eq 'content-desc="Tab 1"|text="Tab 1"' sovera-tree.xml || { echo "mobile a11y tab label 'Tab 1' missing"; exit 1; }
grep -Eq 'content-desc="Ready"|text="Ready"' sovera-tree.xml || { echo "mobile a11y status label 'Ready' missing"; exit 1; }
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
