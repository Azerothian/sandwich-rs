use sandwich::Section;

struct Level;

#[derive(Section)]
struct A {
    #[env("A_LEVEL")]
    level: Level,
}

fn main() {}
