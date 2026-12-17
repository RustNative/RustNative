# The architecture tests' canary

A repository in miniature that breaks each rule `tests/architecture.rs`
checks exactly once; `every_check_rejects_the_canary` fails unless every
check reports exactly what is planted here (gap E12). Nothing here is
compiled. Change it only together with the checks.
