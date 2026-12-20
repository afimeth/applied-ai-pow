#!/bin/sh
# Build n4.sms APK (same no-gradle toolchain as ~/new4-eye/build.sh). Usage: ./build.sh
set -e
D=$(cd "$(dirname "$0")" && pwd)
BT=/home/user/new4-tv-box-re/out/sysctl-reader/sdk/bt/android-14
JAR=/home/user/new4-tv-box-re/out/sysctl-reader/sdk/plat/android-34/android.jar
KS="${KS:-$HOME/.android/debug.keystore}"  # standard Android debug keystore
cd "$D" && rm -rf pkg && mkdir -p pkg/classes
javac -encoding UTF-8 -nowarn -source 11 -target 11 -cp "$JAR" -d pkg/classes src/n4/sms/*.java
$BT/d8 --lib "$JAR" --min-api 29 --output pkg $(find pkg/classes -name '*.class')
$BT/aapt2 compile --dir res -o pkg/res.zip
$BT/aapt2 link -I "$JAR" --manifest AndroidManifest.xml -o pkg/base.apk pkg/res.zip
(cd pkg && zip -q -0 base.apk classes.dex)
$BT/zipalign -f -p 4 pkg/base.apk pkg/aligned.apk
$BT/apksigner sign --ks "$KS" --ks-pass pass:android --out n4sms.apk pkg/aligned.apk
sha256sum n4sms.apk
echo built "$D/n4sms.apk"
