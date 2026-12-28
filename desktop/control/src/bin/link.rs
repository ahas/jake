// The console program a connection to the PC starts: requests from its standard input, or one from the caller
// of a loopback port, carried to the PC's controls.

#[cfg(windows)]
fn main() {
  std::process::exit(jake_control::windows::relay_main());
}

#[cfg(not(windows))]
fn main() {
  eprintln!("BMO-PC-Control-Link runs on Windows alone.");
  std::process::exit(1);
}
