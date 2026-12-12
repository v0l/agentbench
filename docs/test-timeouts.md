# Test timeouts

`.config/nextest.toml` fails any test that runs longer than 5 minutes (a slow note every 60 seconds, then terminate), so a hang ends with the test name in the output instead of stalling the suite. Run the lib suite with:

```
cargo nextest run -p agentbench-server --lib
```

## The hang that was found

The node proxy tests stalled forever when the proxy call was in flight as the link to the primary dropped. `Node::forward_proxy` waits on a oneshot that only a `ProxyDone` frame completes, and nothing cleared the pending calls when the link detached. The link tests also used a 100 ms reading interval, so on a loaded host three missed readings (300 ms) marked the node lost mid test. Both are fixed: `Node::link` drops pending proxy calls on detach (answered with exit 125), and the link and proxy rigs use a 2 s interval.

Regression test: `a_proxy_call_in_flight_when_the_link_drops_gets_an_answer` in `crates/agent-native/tests/remote.rs`.

## Slowest lib tests

On a quiet run with 4 threads the suite takes about 100 s. The slowest, in seconds:

| Test | Time |
|---|---|
| `store::polling_the_issue_list_of_a_large_store_writes_no_temp_pages` | 22 |
| `liveness::every_gui_read_returns_while_eight_threads_hammer_them` | 17 |
| `liveness::the_deadline_names_a_call_that_never_returns` | 10 |
| `restart::a_turn_in_a_tool_call_is_parked_when_it_returns_and_carries_on_after_the_restart` | 6.6 |
| `autopilot::the_loop_deploys_only_at_full_auto_with_the_deploy_toggle_on` | 5.3 |
| `runner::node_loss::a_turn_parks_when_its_node_is_lost_mid_build_and_resumes_with_the_output_when_it_is_back` | 4.9 |
| `runner::deferred_tests::a_supervisor_that_ignores_the_second_of_two_queued_messages_is_not_let_go_idle` | 4.1 |

Every other test is under 4 s.
