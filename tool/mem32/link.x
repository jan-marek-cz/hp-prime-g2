/* The framework's .cargo/config.toml (two folders up) passes -Tlink.x, and
   Cargo adds that to the flags here. This one only names the entry point; the
   linker lays out the program as usual for a static Linux program. */
ENTRY(_start)
