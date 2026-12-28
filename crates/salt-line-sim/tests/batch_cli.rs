use salt_line_sim::{SCREEN_W_MAX, SCREEN_W_MIN};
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
fn out_of_range_widths_stop_before_running_the_batch() {
    for width in [1, SCREEN_W_MIN - 1, SCREEN_W_MAX + 1] {
        let output = batch(&["--width", &width.to_string()]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "width {width}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "--width requires an integer from {SCREEN_W_MIN} to {SCREEN_W_MAX}"
            )),
            "width {width}: {stderr}"
        );
        assert!(output.stdout.is_empty(), "width {width} started a batch");
    }
}

#[test]
fn edge_widths_run_the_requested_batch() {
    for width in [SCREEN_W_MIN, SCREEN_W_MAX] {
        let output = batch(&["--width", &width.to_string()]);
        assert!(output.status.success(), "width {width}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains(&format!("1 seeds x 1 screens = 1 screens, width {width},")));
    }
}

#[test]
fn positive_numeric_flags_run_the_requested_batch() {
    let output = batch(&["--seeds", "2", "--screens", "3", "--width", "321"]);
    assert!(output.status.success(), "{:?}", output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("2 seeds x 3 screens = 6 screens, width 321"));
}
