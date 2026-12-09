use sandwich::Section;

#[derive(Section)]
#[section(title = "x")]
struct A {
    #[env("A_PORT", separator = "|")]
    port: u16,
    #[env("A_NAME", fallback = "x")]
    name: String,
    #[env(default = 1)]
    other: u32,
}

#[derive(Section)]
struct B(u32);

fn main() {}
