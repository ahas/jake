// Gives each Windows program the name and icon Task Manager shows.

fn main() {
  println!("cargo:rerun-if-changed=build.rs");
  if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
    return;
  }
  println!("cargo:rerun-if-changed=../icons/icon.ico");
  for (resource, program) in [("engine.rc", "BMO-PC-Control"), ("link.rc", "BMO-PC-Control-Link")] {
    println!("cargo:rerun-if-changed={resource}");
    embed_resource::compile_for(resource, [program], embed_resource::NONE)
      .manifest_required()
      .expect("the program's resources compile");
  }
}
