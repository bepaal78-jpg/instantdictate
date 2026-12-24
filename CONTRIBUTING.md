# Contributing

Thanks for contributing to InstantDictate.

## Local Setup (Windows)

```powershell
git clone https://github.com/bepaal78-jpg/instantdictate.git
cd instantdictate
cargo test
```

## Checks Before Opening a PR

```powershell
cargo fmt --all -- --check
cargo test
cargo build --release
```

## Pull Requests

- Keep changes focused and small.
- Add or update unit tests for behavior and security fixes.
- Follow existing formatting (`rustfmt`) and module boundaries.
- Never commit secrets, API keys, local paths, or personal data.
