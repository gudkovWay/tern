#!/usr/bin/env bash
# Runs what the messaging service decides about a pushed notification on the
# host JVM: which ids a grant may push for and opening its sealed payload
# (PushPayload) against the known answer every implementation shares
# (tests/sealed-v1.json), a sealed one that takes a notification away included,
# and showing each payload once and in order (PushStore). Likewise what a live
# update shows (LiveUpdateState): the one id a grant may push a content state
# for, opening its text against the known answer every implementation shares
# (tests/activity-v1.json, the same key), that what shows and the state's order
# come from that text and never from the members beside it, that a state whose
# text does not open is dropped, and its states' order beside the
# notifications'. None of these classes touches Android, so no SDK is needed;
# StencilMessagingService and LiveUpdate themselves run only in an APK.
#
#   tools/android/test-push.sh
#
# Requires JDK 9+ (JAVA_HOME is honored), Python 3.11+ for the resources,
# and curl and shasum for the first
# run: LiveUpdateState reads JSON with org.json, which Android has and a JDK
# has not, so the package's reference implementation (pinned) is fetched to
# target/android/deps, where tools/android/build.sh keeps what it fetches.
# Leaves no compiled test files.
set -euo pipefail
cd "$(dirname "$0")/../.."

if (($#)); then
	echo "usage: tools/android/test-push.sh" >&2
	exit 2
fi
java=${JAVA_HOME:+$JAVA_HOME/bin/}java
javac=${JAVA_HOME:+$JAVA_HOME/bin/}javac
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# org.json's reference implementation, checked against its pin whether it was
# fetched now or before.
json=target/android/deps/json-20250517.jar
json_sum=3ea61b2a06e31edf1c91134fe9106b0ebb16628be169f3db75bc7a2b06b45796
fetched=$json
if [[ ! -f $json ]]; then
	fetched=$work/json.jar
	curl -fsSL --retry 3 -o "$fetched" \
		https://repo.maven.apache.org/maven2/org/json/json/20250517/json-20250517.jar
fi
actual=$(shasum -a 256 "$fetched")
if [[ ${actual%% *} != "$json_sum" ]]; then
	echo "test-push.sh: $fetched has SHA-256 ${actual%% *}, not $json_sum" >&2
	exit 1
fi
if [[ $fetched != "$json" ]]; then
	mkdir -p "${json%/*}"
	mv "$fetched" "$json"
fi

# The unchanged production classes, with Java 8 language/API compatibility like
# the APK build.
mkdir "$work/classes"
python3 tools/android/notification-resources.py "$work/res"
"$javac" --release 8 -classpath "$json" -d "$work/classes" \
	lib/platform/src/android/java/so/stencil/platform/PushPayload.java \
	lib/platform/src/android/java/so/stencil/platform/PushStore.java \
	lib/platform/src/android/java/so/stencil/platform/LiveUpdateState.java \
	lib/platform/src/android/java/so/stencil/platform/OutboxCryptoStore.java \
	tools/android/tests/PushPayloadTest.java \
	tools/android/tests/LiveUpdateStateTest.java \
	tools/android/tests/OutboxStoreTest.java
"$java" -classpath "$work/classes" so.stencil.platform.PushPayloadTest \
	tools/android/tests/sealed-v1.json "$work/store"
"$java" -classpath "$work/classes:$json" so.stencil.platform.LiveUpdateStateTest \
	tools/android/tests/activity-v1.json "$work/store" "$work/res"
"$java" -classpath "$work/classes:$json" so.stencil.platform.OutboxStoreTest \
	"$work/outbox"
