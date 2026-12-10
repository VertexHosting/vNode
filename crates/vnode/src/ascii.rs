use crate::VNODE_VERSION;

pub const ASCII_ART_V2: &str = r#"
           ░███    ░██                   ░██
           ░████   ░██                   ░██
░██    ░██ ░██░██  ░██  ░███████   ░████████  ░███████
░██    ░██ ░██ ░██ ░██ ░██    ░██ ░██    ░██ ░██    ░██
 ░██  ░██  ░██  ░██░██ ░██    ░██ ░██    ░██ ░█████████
  ░██░██   ░██   ░████ ░██    ░██ ░██   ░███ ░██
   ░███    ░██    ░███  ░███████   ░█████░██  ░███████ v{ver}
"#;

pub const ASCII_ART_V4: &str = r#"
        こんにちは！(๑╹ω╹๑ )

        █   █        █   █      █
█       █   █        █   █ ██████████ ██████████
 █     █  ██████████ █   █      █             █
      █     █     █  █   █   █  █ █          █
    ██      █           █   █   █  █      █ █
  ██        █          █   █   ██   █      █
██           ██████  ██         █           █ v{ver}
"#;

pub fn make_ascii(v: u8) -> String {
    let art = match v {
        4 => ASCII_ART_V4,
        _ => ASCII_ART_V2,
    };

    art.replace("{ver}", VNODE_VERSION)
}

pub fn make_ascii_rand() -> String {
    make_ascii(if rand::random_bool(0.1) { 4 } else { 2 })
}