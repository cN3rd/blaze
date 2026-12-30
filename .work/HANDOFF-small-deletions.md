# Handoff: smaller deletions (examples, tests of removed machinery, known failures)

## Working rules (read first; they override anything below)

1. **Work in the main worktree.** Only `/home/cnf3rd/repos/blaze`, on branch
   `std-own-allocapi`. Don't create git worktrees, clones, copies or branches; don't switch
   branches. Start every shell command with `cd /home/cnf3rd/repos/blaze &&`. Before you start and
   before each commit, `git rev-parse --show-toplevel` must print `/home/cnf3rd/repos/blaze`
   and `git branch --show-current` must print `std-own-allocapi`. Otherwise stop.
2. **Work quickly.** Make the smallest change that completes the task. Batch related edits, then
   run one compile check, not one per edit. Don't re-run a command that already passed, don't
   explore beyond the task, don't read whole large files (use `grep -n` and line ranges), and
   don't sit idle: if something is running, do non-editing work (notes, the report) meanwhile.
3. **Use the incremental cache and kache. Never throw them away.**
   - Prefix every cargo command with `. .work/bin/fastenv.sh &&`. That sets kache
     (`RUSTC_WRAPPER`), mold and the shared `RUSTFLAGS`.
   - Keep the shared `target/` directory. Never run `cargo clean`. Never set
     `CARGO_TARGET_DIR`, `CARGO_INCREMENTAL=0` or extra `RUSTFLAGS`: any of these invalidates
     both caches and forces a full rebuild of the 2.6M-line workspace. The Cargo profiles already
     have `incremental = true`; leave them alone.
   - Build the same package sets every time, so cached results are reused:
     `cargo +nightly check --workspace --all-targets`,
     `cargo +nightly build --profile dev-fast -p blaze-cli -p blaze-launcher`, or `-p <one crate>`
     while iterating on a single crate.
   - If you need different lint levels (for example for `cargo fix`), change
     `[workspace.lints.rust]` in the root `Cargo.toml` temporarily and restore it with
     `git checkout -- Cargo.toml` afterwards. Don't use `RUSTFLAGS` for that.
4. **Never stall on tests.**
   - While working, use the compile check plus crate-local tests for the code you changed:
     `. .work/bin/fastenv.sh && RUST_MIN_STACK=67108864 cargo +nightly test -p <crate> --lib -- <filter>`.
   - Run the full workspace suite (30–60 minutes) **once, at the end**. Start it detached with
     `nohup bash .work/bin/fulltests.sh >/dev/null 2>&1 &`, then poll with
     `.work/bin/waittests.sh` (prints `DONE` or `RUNNING <n>`, returns within 10 minutes).
   - Never run the full suite in the foreground, and never wait for it inside one long command.
   - Give up and report if it isn't `DONE` after 9 polls (90 minutes), or if `<n>` doesn't
     change for 3 polls.
   - Don't edit files while it runs.
   - Compare against the known failures in `.work/tests-baseline.txt` (if that file doesn't exist,
     use `.work/tests-merges.txt`, which has 72). Only `NEW FAILURE` lines count; deleted tests simply disappear.
   - Smoke test: `.work/bin/smoke.sh .work/smoke-new.txt` (a few minutes; must print `SMOKE OK`).

## Goal
Delete code that no longer serves anything. No behaviour changes to the shipped binary.

## Steps (one commit each)

1. **`examples/` programs.** There are about 45 files across blaze-proc-macro, blaze-ladder,
   blaze-scope, blaze-manifest, blaze-expand, blaze-core, blaze-consteval, blaze-world,
   blaze-typeck and blaze-ty (`find crates -path '*/examples/*.rs'`). For each example, check
   whether anything uses it:
   `grep -rn '<example name>' .github xtask docs/*.md crates --include=*.rs --include=*.toml --include=*.yaml --include=*.md | grep -v '^crates/<its crate>/examples/'`,
   plus any `[[example]]` entry in its `Cargo.toml`. Delete the examples nobody uses, along with
   their `[[example]]` entries and any dev-dependencies only they used. Keep the ones referenced
   by CI, xtask or docs and list them in the Report. Compile check after the batch.
2. **Tests of deleted machinery.** Delete test files, or individual `#[test]` functions, whose
   subject no longer exists:
   - allocator frames and bump frames: `crates/blaze-ladder/tests/per_fn_bump_frame_allocs.rs`, and grep tests for `frame`, `bump`, `Scratch`, `arena` that assert allocation counts;
   - census and survey programs that are really reports rather than tests (`*census*`, `perfladder_body_scaling`, `check_speed`): keep a test if it asserts behaviour, delete it if it only prints numbers;
   - anything that references a crate or module deleted in this branch (`git log --stat --diff-filter=D --oneline origin/main..HEAD -- crates` lists deleted files).

   Run the crate-local tests for each touched crate.
3. **Ladder's test-only straight-line pipeline.** In `crates/blaze-ladder/src/run.rs`, `run::run`,
   `build_over` and `run_built` (and what only they use) are called only by ladder's own tests
   (`tests/canary_ladder.rs`), its `examples/` and its inline tests. blaze-session's build uses
   only `run::closure`, `run::make_one`, `run::special` and shared types.
   1. Confirm with `grep -rn 'blaze_ladder::run::' crates --include=*.rs | grep -v '^crates/blaze-ladder'`.
   2. Delete the straight-line entry points, their exclusive helpers and their tests. Keep
      everything session or blaze-cli-* uses.
   3. If the canary tests cover behaviour that no session test covers, list them in the Report
      instead of deleting them.
4. **Triage the 72 known failures** (`grep FAILED .work/tests-baseline.txt`, or
   `.work/tests-merges.txt` if the baseline file doesn't exist).
   1. For each, read its panic message (`---- <name> stdout ----` block) and classify it:
      (a) it tests machinery deleted in this branch;
      (b) the expectation is stale because of an intended change (a renamed message, a changed count);
      (c) a real bug.
   2. Delete the (a) tests.
   3. For (b), update the expectation only when the commit that changed the behaviour is
      clearly intentional (cite it in the commit message).
   4. Leave (c) untouched and list them in the Report, with one line per test giving the likely
      cause.
   5. Don't spend more than about 3 minutes per test: when unsure, leave it as (c).
5. **Verify:** one detached full run (Working rules, rule 4), compared with
   `.work/tests-baseline.txt`. The deleted and fixed tests disappear from the failure list; there
   must be no `NEW FAILURE`. Then run the smoke. Then copy the new run to `.work/tests-baseline.txt`.

## Report (fill in)
- Examples deleted / kept: 37 Rust files deleted (including proc-macro's common module); retained `blaze-expand`'s `rules_core`, `rules_compare/compare.rs` and its digest, `blaze-proc-macro/clang_shelf` (referenced by an export test), and `blaze-world/names` (referenced by CI); manifest fixtures were retained.
- Tests of removed machinery deleted: `per_fn_bump_frame_allocs.rs`, `front2_census.rs`, `jit_run/expand_census.rs` and its registration. Kept `flow_census{,_core}` (assert the borrow gate), `foreign_census_of_library` (asserts scanner behavior and library layout), and `perfladder_body_scaling` (asserts reuse, errors and bounds).
- Straight-line pipeline: test-only `run`, `build_over`, `run_built`, build/run wrappers and their types are gated to ladder's `testing` feature; `closure`, `make_one`, `special`, shared types and `build_records_for_unit` remain available to session. Deleted five retired-language canary rungs; retained plain-Rust canaries: `rung_0_primitives_heap_and_statics`, `rung_1_closures_pin_iterators_control_flow`, `rung_1_catch_unwind_panic_reaches_unwind_boundary`, `rung_2_command_env_maps_io_and_assign_op`, `rung_2_tail_call_become_constant_stack`. No session test covers these exact in-process runtime combinations. The ladder's other plain-Rust callers are retained behind the test feature.
- Failure triage (a/b/c counts; list of c): a=1 (`std_corpus_records_and_digests`, blaze-std deleted); b=7 (`core_corpus_records_and_digests`, `a_unit_kept_by_its_key_is_the_bytes_a_relint_makes`, `a_member_item_trips_a_rule_and_check_prints_it_as_a_warning`, `skip_lints_omits_stage_lints_and_never_certifies_for_blaze_check`, `engine_unit_files_reach_after_a_manifest_edit`, `on_unsupported_host_every_run_is_refused_for_want_of_a_sandbox`, `checkout_file_items_proof_follows_the_allocation_only`); c=64 (below). Commits cited in 319d9522e8.
- c `front2::borrows::callee_value_end_to_end_tests::callee_value_workspace_patterns_end_to_end`: callee value inference refuses a Rust for-loop.
- c `front2::borrows::default_arg_region_tests::defaulted_type_arg_lifetimes_soundness`: default argument lifetime falsely outlives its bound.
- c `front2::borrows::wave26c_top1k_borrowck_classes_tests::wave26c_top1k_front2_borrowck_classes`: negative ADT self-field case is accepted.
- c `front2::borrows::wave5_front2_soundness_tests::wave5_front2_blockers_and_soundness`: lowering refuses a parameterized supertrait type node.
- c `build::tests::aot_link_publishes_cold_images_and_patches_warm_function_slots`: AOT warm-slot byte count changed (5 vs 3).
- c `build::tests::lir_stub_write_before_publish_crash_resume_and_gc_dst`: unrooted GC canary survived.
- c `engine_check::r4_tests::exhaustive_program_stages_the_checked_main_with_its_facts`: two main facts staged instead of one.
- c `engine_check::r4_tests::entry_and_checked_callee_are_emitted_once_before_the_walk`: six emissions instead of three.
- c `build::tests::export_walk_blzlir02_survives_mid_walk_concurrent_gc_without_missing_built_lir`: disabled pinning did not trigger the planted GC failure.
- c `engine_heads::heads_frame_caps_tests::reentered_heads_clear_stale_refusals_and_require_producers_propagates_root_absent_to_cycles`: mutual cycle does not propagate a missing root.
- c `engine_check::r4_tests::reachability::reachable_reports_newly_live_error_after_edit`: ready forward wake misses an edited key.
- c `engine_lines::replay_tests::certified_stdout_needs_no_source_and_fixes_keep_the_listing_path`: replay fixture has no expected fix.
- c `engine_lines::replay_tests::dropped_partial_write_is_caught`: replay control has no expected fix.
- c `engine_lines::replay_tests::incompatible_presentation_is_caught`: replay control has no expected fix.
- c `engine_lines::replay_tests::restarted_render_equals_fresh_after_edits_and_short_writes`: replay control has no expected fix.
- c `engine_lines::replay_tests::stale_line_placement_is_caught`: replay control has no expected fix.
- c `macros::elision_tests::scans_transitive_consumers_and_declines_mixed_package_origins`: mixed origins scan is nonempty.
- c `run_ids::tests::sharded_run_ids_reused_shards_survive_liveness_reached_gc`: GC did not sweep the unrooted control.
- c `store::roots::tests::keep_warm_boot_image_with_placed_preserves_placed_content_keys_under_gc`: GC did not sweep the unrooted control.
- c `engine_check::r4_tests::reachability::demand_driven_reachable_build_skips_200_unused_functions_and_shares_store_keys`: 402 bodies re-entered instead of 200.
- c `tests::engine_body_memory_tests::a_failed_fact_read_replays_until_its_input_changes`: failed fact head cannot be resolved.
- c `tests::engine_body_locals_tests::engine_check_makes_a_bodys_own_items_in_its_own_store`: local body borrows refuse missing Copy/lang facts.
- c `tests::engine_borrow_forms_tests::clap_autoref_hrtb_rejects_static_from_impl`: dependency trait path is unresolved.
- c `tests::engine_check_tests::engine_check_checks_a_static_or_const_declared_in_a_body_once`: local static/const gets missing Copy/lang facts.
- c `tests::engine_check_tests::app_prefers_its_dependency_to_a_larger_unrelated_answer`: four tasks entered instead of only app.
- c `tests::engine_check_tests::multi_target_check_reuses_outlines_and_preserves_each_cfg_answer`: checkout discovery rejects a parent Cargo.toml.
- c `tests::engine_check_tests::scoped_ready_repairs_only_the_unbacked_body`: stored source answer lacks its pointer index.
- c `tests::engine_check_tests::widening_repairs_a_missing_signature_and_reuses_standing_bodies`: stored source answer lacks its pointer index.
- c `tests::engine_edit_rows_tests::directory_module_head_edit_rechecks_dependents`: edit row enters incorrect dependents.
- c `tests::engine_check_tests::scoped_check_and_export_reuse_prior_own_scoped_base`: warm dependency bodies are not reused.
- c `tests::engine_edit_rows_tests::r5_a_refused_async_method_uses_its_signature_range`: edit row's expected body/head grain differs.
- c `tests::engine_edit_rows_tests::r11_an_unrelated_impl_added_enters_no_existing_body`: adding an unrelated impl enters existing bodies.
- c `tests::engine_edit_rows_tests::r5_a_local_fn_body_edit_enters_only_the_enclosing_body`: local fn edit enters extra bodies.
- c `tests::engine_edit_rows_tests::r6_a_private_fn_added_enters_its_head_and_body`: new private fn enters extra tasks.
- c `tests::engine_edit_rows_tests::r8_an_unused_pub_fn_added_enters_its_head_and_body`: new public fn enters extra tasks.
- c `tests::engine_head_notes_tests::an_array_head_depends_on_its_initializer_and_called_const_fn_across_members`: no unit froze the local head.
- c `tests::engine_head_notes_tests::restored_array_heads_match_fresh_after_reordered_edits`: no unit froze the local head.
- c `tests::engine_expansion_heads_tests::engine_expansion_heads_edit_rows`: macro edit entered seven heads instead of one.
- c `tests::engine_heads_once_tests::directory_module_heads_use_the_planned_signature`: signature cell has no stored run.
- c `tests::engine_heads_once_tests::a_head_selecting_a_trait_constant_reads_the_dependency_head_cells`: signature cell has no stored run.
- c `tests::engine_heads_once_tests::incremental_heads_opens_only_active_member_scopes_and_wakes_moved_readers`: four signatures entered instead of one.
- c `tests::engine_lazy_expansions_tests::two_bodies_one_call_wrote_demand_its_text_once_per_records_opening`: expansion text reads are zero rather than one per unit.
- c `tests::engine_heads_once_tests::each_head_is_frozen_once_and_its_readers_follow_its_meaning`: head read grain or stored-job length differs.
- c `tests::engine_ready_edit_tests::a_build_dependency_edit_under_a_standing_graph_is_served_not_refused`: scripts stage re-entered after a lookup moved.
- c `tests::engine_ready_edit_tests::cut_scope_member_stands_on_ready_edit_and_invalidates_when_dep_fixed`: ready root key differs from phases.
- c `tests::engine_ready_edit_tests::a_signature_edit_under_ready_is_refused_by_kind`: signature edit did not enter its moved head.
- c `tests::engine_ready_edit_tests::ready_edit_succeeds_with_failed_and_cut_workspace_members_and_matches_phases`: ready root key differs from phases.
- c `tests::engine_refusal_causes_tests::refusal_profile_orders_counts_then_causes_and_names_the_first_file`: refusal profile counts doubled.
- c `tests::engine_refused_reads_tests::a_failed_head_does_not_reenter_on_an_unrelated_body_edit`: unrelated edit enters extra bodies.
- c `tests::engine_ready_edit_tests::the_driver_is_chosen_up_front_and_a_forced_ready_refuses`: forced ready did not refuse a signature edit.
- c `tests::engine_scope_reads_tests::phases_crate_scope_edit_opens_only_asked_scope_crates_and_pages_standing_shelf`: opened ten scope crates instead of only asked crates.
- c `tests::engine_scope_reads_tests::ready_body_edit_runs_each_body_once_and_skips_unused_dep_headers`: opened twelve unused dependency headers.
- c `tests::engine_scope_reads_tests::ready_body_edit_with_impl_lookup_skips_unused_dep_crate_scope_opens`: opened ten unused dependency scopes.
- c `tests::engine_scope_reads_tests::phases_moved_heads_uses_paged_heads_overlay_and_matches_fresh`: paged overlay probes 35 unrelated signatures.
- c `tests::engine_unit_heads_tests::directory_module_heads_select_the_defining_instance`: signature cell has no stored run.
- c `tests::fix_tests::the_agent_view_of_a_syntax_error_and_an_unresolved_import`: unresolved finding ID differs (6vqxt vs yvsnk).
- c `tests::include_data_tests::an_expression_include_in_a_body_is_planned_and_checks_clean`: include expression exits with status 4.
- c `tests::include_data_tests::a_created_include_file_enters_its_reader_again`: created include file does not invalidate its certificate.
- c `tests::include_outside_tests::include_outside_workspace_root_compiles_and_invalidates_on_edit`: external include edit did not produce a type error.
- c `tests::include_outside_tests::sibling_path_deps_and_repo_internal_path_attr_check_end_to_end_and_refuse_escape`: transitive sibling include did not produce a type error.
- c `tests::signature_grain_tests::a_head_edit_inside_an_impl_moves_its_readers_alone`: impl head edit enters extra readers.
- c `tests::signature_grain_tests::an_impl_fn_head_is_read_by_its_callers`: impl head edit enters extra readers.
- c `tests::signature_grain_tests::expansion_bodies_tests::a_method_written_by_a_macro_inside_an_impl_block_is_checked_at_its_call`: macro-written method still emits type errors.
- c `tests::engine_ready_edit_tests::the_ready_setup_reads_back_only_the_visited_members_outlines`: ready root key differs from phases.
- Full tests / smoke / new baseline count: one detached full run completed in 86 test binaries; 72 baseline failures -> 64 remaining, 8 removed (1 a + 7 b), no `NEW FAILURE`. Smoke: `SMOKE OK`, all steps passed and 20/20 warm runs passed; output `.work/smoke-small-1.txt`. The full output was copied to `.work/tests-baseline.txt`. Code changes: 13,285 lines removed across steps 1–4 (the report is separate).
