# Logic belongs to xtask.
set positional-arguments
default:
    @just --list

build-platform *args:
    cargo xtask build-platform "$@"

repo-lint *args:
    cargo xtask repo-lint "$@"

checkout-env *args:
    cargo xtask checkout-env "$@"

netsuite-live *args:
    cargo xtask netsuite-live "$@"
