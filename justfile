set shell := ["bash", "-euo", "pipefail", "-c"]

export SOURCE_DATE_EPOCH := "1765411200"

default: check

fmt:
    treefmt --fail-on-change
    just --fmt --unstable --check

fmt-fix:
    treefmt
    just --fmt --unstable

lint:
    cargo clippy --offline --locked --workspace --all-targets -- -D warnings

test:
    cargo nextest run --offline --workspace --locked --no-tests=fail

doc:
    RUSTDOCFLAGS="-D warnings" cargo doc --offline --locked --no-deps --workspace

deny:
    GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0="${MACRODOC_ADVISORY_DB_SRC:-}" cargo deny --offline --locked check all

bindgen-uniffi:
    source scripts/m-common.sh && macrodoc_bindgen_uniffi "$PWD"

verify-android-elf:
    source scripts/m-common.sh && macrodoc_build_android_ffi_so "$PWD" 1

verify-ios-ffi:
    source scripts/m-common.sh && macrodoc_verify_ios_ffi "$PWD"

verify-pdfa:
    m-pdfa

verify-all: (check "--cargo-profile" "release") verify-pdfa verify-android-elf
    if [ "$(uname -s)" = "Darwin" ]; then source scripts/m-common.sh && macrodoc_verify_ios_ffi "$PWD"; fi

env-doctor:
    m-env-doctor

check *args:
    m-check {{ args }}

ios *args:
    m-ios {{ args }}

ios-deploy *args:
    m-ios-deploy {{ args }}

icon *args:
    m-icon {{ args }}

android *args:
    m-android {{ args }}

services-up:
    m-services up

services-down:
    m-services down

services-e2e:
    m-services e2e

packs-up:
    m-services packs-up

packs-down:
    m-services packs-down

packs-status:
    m-services packs-status

hw-ios *args:
    m-hw-ios {{ args }}

hw-android *args:
    m-hw-android {{ args }}

train *args:
    m-train {{ args }}

train-cloud-auth:
    m-train cloud-auth

train-cloud *args:
    m-train cloud {{ args }}

bench *args:
    m-bench {{ args }}

models-hydrate:
    m-models hydrate

models-pack:
    m-models pack

models-verify:
    m-models verify

models-clean:
    m-models clean

clean:
    m-clean
