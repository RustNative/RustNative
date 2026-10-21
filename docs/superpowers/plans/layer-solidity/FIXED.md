# Fixed findings

- L3-F12 — Refuse input at disabled or hidden nodes in the core's dispatch — `input_at_a_disabled_or_hidden_node_never_reaches_update` (rustnative-core `tests/input_routing.rs`)
- L9-F1 — Bind Live sessions to their creator and seal the state clients carry — `a_second_client_with_anothers_session_id_gets_a_fresh_session`, `a_resume_while_the_old_socket_is_open_keeps_the_new_one` (rustnative-sync `tests/live.rs`)
- L9-F2 — Bind Live sessions to their creator and seal the state clients carry — `a_forged_snapshot_in_hello_is_refused`, `sealed_state_resumes_only_its_own_session`, `a_screen_survives_a_reconnect_and_a_deploy`
- L9-F3 — Bind Live sessions to their creator and seal the state clients carry (core half in "Refuse input at disabled or hidden nodes in the core's dispatch") — `a_click_at_a_disabled_or_hidden_node_never_reaches_update`, `an_oversized_wire_key_is_dropped`
- L9-F4 — Bind Live sessions to their creator and seal the state clients carry — `one_client_cannot_hold_more_than_its_share_of_sessions`, `a_client_flooding_frames_is_closed`, `long_offline_typing_arrives_within_the_frame_rate`; the message and frame size bounds were already in place; the Origin check applying only to browsers is kept on purpose: a session is now a capability (id plus secret), not cookie authority, so a non-browser client gains nothing by skipping it
- L9-F48 — Bind Live sessions to their creator and seal the state clients carry — `a_resume_while_the_old_socket_is_open_keeps_the_new_one`
- L9-F2, L9-F4 (review round 1) — Make Live session ceilings atomic and refuse stale seals — `simultaneous_hellos_cannot_overshoot_a_clients_share`, `an_older_seal_cannot_roll_a_session_back`, `a_foreign_or_tampered_seal_with_ones_own_id_is_refused`
