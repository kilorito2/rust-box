# Helping out

**You don't need to know how to program.** What helps most right now is trying it on real computers and networks, and telling how it went in [Issues](https://github.com/kilorito2/rust-box/issues/new/choose). Start with a test folder. Spanish is fine too.

Never post link codes (`RUST1…`, `RUST2…`) or recovery keys, and look at the logs before sharing them: they have the names of your files.

## If you want to change the code

1. For anything larger than a small fix, open an issue first, so nobody works for nothing.
2. The [README](README.md#development) explains how to build and test it, and [DECISIONS.md](DECISIONS.md) why things are the way they are.
3. Before sending a pull request, these have to pass:
   ```sh
   cargo fmt --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```
4. A fix comes with a test that fails without it. Anything that touches people's files also needs the stress test: `cargo run -p rustbox-stress`.

What matters most, in this order: never losing a file, being easy for someone who isn't technical, and using few resources. New dependencies need a good reason.
