//! LORE terminal identity banner.

pub const LORE_LOGO: &str = r#"
                    |
                    |
                    o
                    |
               /----|
              /     |
             /      |  o
            |       |
            |   <>  |
       oOo  |-------|  oOo
     ========================
    ||*  ###  ( )  ###  *||
   |||* ########### *|||
  ||||* ###     ### *||||
  ||||* ##  ( )  ## *||||
   ||||* ##     ## *||||
    ||||* ####### *||||
     ||||* ##### *||||
      ||||* ### *||||
       ||||* # *||||
        ||||***||||
         ||||*||||
          |||||||
           |||||
            |||
             V
"#;

pub fn should_print_banner() -> bool {
    // Check if stdout is a TTY.
    // Use a simple heuristic: check if stdout is a terminal.
    // We'll use std::io::IsTerminal if available (Rust 1.70+).
    use std::io::IsTerminal;
    std::io::stdout().is_terminal()
}

pub fn print_banner(version: &str) {
    let logo_lines: Vec<&str> = LORE_LOGO.lines().collect();
    let logo_width = logo_lines.iter().map(|l| l.len()).max().unwrap_or(0);

    let panel = vec![
        "LORE".to_string(),
        "Architecture and capability checks for Rust and Go".to_string(),
        format!("v{}", version),
        "".to_string(),
        "Get started".to_string(),
        "  lore init     write a starter lore.toml".to_string(),
        "  lore check    scan + rules + evidence policy".to_string(),
    ];

    // Check terminal width.
    let cols = terminal_columns();
    if cols >= 88 {
        // Side by side.
        let max_lines = logo_lines.len().max(panel.len());
        for i in 0..max_lines {
            let logo = logo_lines.get(i).copied().unwrap_or("");
            let padded = format!("{:width$}", logo, width = logo_width);
            let panel_line = panel.get(i).cloned().unwrap_or_default();
            println!("{}  {}", padded, panel_line);
        }
    } else {
        // Stacked.
        for line in &logo_lines {
            println!("{}", line);
        }
        println!();
        for line in &panel {
            println!("{}", line);
        }
    }
}

fn terminal_columns() -> usize {
    // Try to get terminal width from COLUMNS env or ioctl.
    if let Ok(cols) = std::env::var("COLUMNS") {
        if let Ok(n) = cols.parse::<usize>() {
            return n;
        }
    }
    // Default to 80 if unknown.
    80
}
