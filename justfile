# Logic belongs to xtask.
set positional-arguments
default:
    @just --list

build-platform *args:
    cargo xtask build-platform "$@"

repo-lint *args:
    cargo xtask repo-lint "$@"

lane-start *args:
    cargo xtask lane-start "$@"

netsuite-live *args:
    cargo xtask netsuite-live "$@"
