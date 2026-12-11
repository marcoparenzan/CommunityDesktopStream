//! The viewer is a Win32 program; on other systems only a stub is built so the
//! workspace compiles (the macOS port covers the recorder).

#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() {
    win::main()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("viewer: Windows only");
    std::process::exit(1);
}
