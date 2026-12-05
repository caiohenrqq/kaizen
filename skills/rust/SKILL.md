---
name: rust
description: Use when writing or reviewing Rust code that changes error handling, ownership, integer conversions, module boundaries, or test fixtures.
---

# Rust

Written from zero. Use CODE-004, CODE-007, and CODE-011 for the shared rules.

- Use typed errors where callers need to handle specific failures. Keep the underlying error as the source when wrapping it. Include the failed operation and its relevant file or input when you report it.
- Accept borrowed input at boundaries that only read it. Take ownership when a function stores or consumes the value. Convert to an owned value at that boundary.
- Use `TryFrom` or `try_into` for conversions that can lose range. Handle the conversion error. Use `From` or `into` for infallible conversions.
- Keep submodules next to their parent module. Keep helpers private and re-export only items that callers need through the parent.
- Assemble secret-like test fixtures at runtime from inert fragments. Use dummy values and split private-key markers and token prefixes so the source contains no complete secret-shaped string. See [kaizen issue #5](https://github.com/caiohenrqq/kaizen/issues/5).

Read [Microsoft's Pragmatic Rust Guidelines](references/pragmatic-rust-guidelines.txt) when you need more detail on Rust API design. See NOTICE for the pinned export.
