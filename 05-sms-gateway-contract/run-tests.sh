#!/bin/sh
# new4.sms/1 test receipt: mock gateway suite + Java classifier host test. No phone, no SMS.
set -e
D=$(cd "$(dirname "$0")" && pwd); cd "$D"
python3 -W ignore -m unittest -v tests/test_sms.py </dev/null
T=$(mktemp -d); javac -encoding UTF-8 -d "$T" android/src/n4/sms/Sensitive.java android/hosttest/SensitiveTest.java
java -cp "$T" SensitiveTest vectors/classifier.json; rm -rf "$T"
