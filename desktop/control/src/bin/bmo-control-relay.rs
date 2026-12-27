// The console program a connection to the PC starts: one request from its standard input, or from the one
// caller of a loopback port, carried to the PC's controls.

#[cfg(windows)]
fn main() {
  std::process::exit(jake_control::windows::relay_main());
}

#[cfg(not(windows))]
fn main() {
  eprintln!("bmo-control-relay runs on Windows alone.");
  std::process::exit(1);
}
