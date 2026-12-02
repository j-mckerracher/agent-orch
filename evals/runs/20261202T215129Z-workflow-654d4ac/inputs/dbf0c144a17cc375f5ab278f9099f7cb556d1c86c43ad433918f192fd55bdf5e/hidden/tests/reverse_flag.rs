use std::process::Command;

fn run(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_rustfixture"))
        .args(args)
        .output()
        .expect("rustfixture starts");
    assert!(output.status.success(), "exit status: {}", output.status);
    String::from_utf8(output.stdout).expect("utf-8 output")
}

#[test]
fn reverse_flag_reverses_the_order() {
    assert_eq!(run(&["--reverse", "1", "2", "3"]), "3, 2, 1\n");
}

#[test]
fn output_without_the_flag_keeps_the_order() {
    assert_eq!(run(&["1", "2", "3"]), "1, 2, 3\n");
}

#[test]
fn the_flag_changes_the_output() {
    assert_ne!(run(&["--reverse", "1", "2", "3"]), run(&["1", "2", "3"]));
}
