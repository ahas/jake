// The engine that sees and works a PC with no desktop app on it: a windowless program the relay has the
// person's own desktop start.
#![windows_subsystem = "windows"]

#[cfg(windows)]
fn main() {
  let code = jake_control::windows::engine_process().unwrap_or_else(jake_control::windows::engine_main);
  std::process::exit(code);
}

#[cfg(not(windows))]
fn main() {
  eprintln!("BMO-PC-Control runs on Windows alone.");
  std::process::exit(1);
}
