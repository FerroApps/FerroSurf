//! Exposes the pinned Servo revision (from this crate's Cargo.toml) as `FERROSURF_SERVO_REV`,
//! shown on ferro://about.

fn main() {
    println!("cargo:rerun-if-changed=Cargo.toml");
    let manifest = std::fs::read_to_string("Cargo.toml").unwrap_or_default();
    let rev = manifest
        .lines()
        .find(|l| l.starts_with("servo = "))
        .and_then(|l| l.split("rev = \"").nth(1))
        .and_then(|r| r.get(..12))
        .unwrap_or("unknown");
    println!("cargo:rustc-env=FERROSURF_SERVO_REV={rev}");
}
