# Canary sealing audit

`Decided` and `Implemented` are decided; `NewChoice` and `NewHook` are
new and unsealed; `GoneSince` has a row but is no longer unsealed.

| Item | Kind | Decision | Why |
|---|---|---|---|
| `canary::Decided` | enum | exhaustive | complete by design |
| `canary::Implemented` | trait | open | users implement it |
| `canary::GoneSince` | enum | pending |  |
