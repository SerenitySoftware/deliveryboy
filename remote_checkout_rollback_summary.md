# remote_checkout_rollback tests

## Files

- `/tests/remote_checkout_rollback.rs` — 6 integration tests + 1 fixture helper test

## Tests

| # | Test | Status |
|---|------|--------|
| 1 | `remote_checkout_failed_health_rolls_back_all_services_and_emits_ndjson` | ✅ |
| 2 | `remote_checkout_incomplete_image_set_fails_rollback_without_mixed_stack` | ✅ |
| 3 | `remote_checkout_first_release_unwinds_with_down_and_records_none` | ✅ |
| 4 | `deploy_json_redacts_secrets_in_stdout_and_stderr` | ✅ |
| 5 | `remote_checkout_happy_path_with_explicit_sha_exits_0_and_records_history` | ✅ |
| 6 | `invalid_explicit_sha_exits_2` | ✅ |
| 7 | `remote_checkout_git_ref_detaches_and_restores_branch` | ✅ |

## Results

- 7 tests run, 7 passed, 0 failed
