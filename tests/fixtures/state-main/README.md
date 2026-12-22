# main's saved state and session starts

What main saves for the mock app (`app::test_support::acme_app`) and how it starts its sessions, which a sandbox-off state and session on this branch must match byte for byte (`store::tests::main_state_saves_back_byte_for_byte`, `app::events::clones::a_sandbox_off_state_is_saved_as_main_saves_it`, `app::launch::tests::sandbox_off_sessions_start_as_main_starts_them`).

Written from main at 24c7127, by main's own code; `launch.json` again by the change that has taskman tell Claude sessions of messages (its hooks, `taskman read` on the allow-list and the briefs' lines on it), merged with main at 4d85543a (the briefs' `taskman events --wait`). To write them again when main changes what it saves or starts, from a checkout of main (a throwaway worktree: `git worktree add --detach /dev/shm/main-fixture origin/main`):

1. Append this test to `src/app/test_support.rs`:

   ```rust
   #[test]
   fn write_main_fixture() {
       let out = std::path::PathBuf::from(std::env::var("FIXTURE_OUT").unwrap());
       let mut app = acme_app();
       app.try_save().unwrap();
       app.save_config();
       std::fs::create_dir_all(&out).unwrap();
       std::fs::copy(crate::store::state_dir().join("tickets.json"), out.join("tickets.json")).unwrap();
       std::fs::copy(crate::store::config_path(), out.join("config.json")).unwrap();
   }
   ```

2. Add this test to `mod tests` in `src/app/launch.rs`:

   ```rust
   #[test]
   fn write_main_launch_fixture() {
       let out = std::path::PathBuf::from(std::env::var("FIXTURE_OUT").unwrap());
       let app = acme_app();
       let state = crate::store::state_dir().display().to_string();
       let mut all = Vec::new();
       for key in ["ENG-52", "acme-lead"] {
           let l = launch_of(&app, key);
           let env: Vec<_> = l.env.iter().map(|(k, v)| json!([k, v.to_string_lossy()])).collect();
           all.push(json!({"key": key, "program": l.program, "args": l.args, "cwd": l.cwd, "env": env}));
       }
       let text = serde_json::to_string_pretty(&all).unwrap().replace(&state, "<state>");
       std::fs::create_dir_all(&out).unwrap();
       std::fs::write(out.join("launch.json"), text + "\n").unwrap();
   }
   ```

3. Run `FIXTURE_OUT=<this folder> cargo test --bin taskman write_main_`, then remove the worktree, and say in the commit which main commit they're from.
