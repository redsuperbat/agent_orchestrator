# AGENTS.md

## Quality gates

Always run the gates to validate your work, the gates are:

- cargo build
- clippy
- cargo fmt

## Testing

- Do not write unit tests in this repo. No `#[cfg(test)]` modules or `#[test]` functions in `src/`.
- Write only black box tests, and put them in the `tests/` directory.
- Black box tests use the public interface only: run the built binary and check its output and behavior. They must not depend on internal implementation details.
