#[path = "../../src/bin/cargo/commands/report/build_space.rs"]
mod build_space;

// Use the same accounting implementation with paths resolved by Cargo metadata.
// The full build separately exercises the real report subcommand.
#[cfg(not(test))]
fn main() -> std::io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let build = args.next().expect("build path");
    let target = args.next().expect("target path");
    let limit = args.next().expect("byte limit");
    let limit = limit.to_str().unwrap().parse().unwrap();
    println!(
        "{}",
        build_space::render(build.as_ref(), target.as_ref(), Some(limit))?
    );
    Ok(())
}
