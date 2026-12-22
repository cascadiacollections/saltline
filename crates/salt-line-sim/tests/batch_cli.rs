use std::process::{Command, Output};

fn batch(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_batch"))
        .args(["--seeds", "1", "--screens", "1", "--fast"])
        .args(args)
        .output()
        .expect("run batch")
}

#[test]
fn invalid_numeric_flags_stop_before_running_the_batch() {
    for flag in ["--seeds", "--screens", "--width"] {
        for value in [None, Some("typo"), Some("0")] {
            let mut args = vec![flag];
            args.extend(value);
            let output = batch(&args);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
            assert!(stderr.contains(flag), "{args:?}: {stderr}");
            assert!(output.stdout.is_empty(), "{args:?} started a batch");
        }
    }
}

#[test]
fn positive_numeric_flags_run_the_requested_batch() {
    let output = batch(&["--seeds", "2", "--screens", "3", "--width", "321"]);
    assert!(output.status.success(), "{:?}", output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("2 seeds x 3 screens = 6 screens, width 321"));
}
