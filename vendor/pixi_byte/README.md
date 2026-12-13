# PixiByte

The source and license come from [orinium-browser/pixi_byte at 74c37d3](https://github.com/orinium-browser/pixi_byte/tree/74c37d3db6fa5bdce882e9b547762fa1f4f52311).
The manifest omits upstream benchmarks, test dependencies and build profiles.

This copy lets Orinium build with local crash fixes until they ship upstream.
Use `git log -- vendor/pixi_byte/src` to review the patches and
`cargo test --test js_engine_test` to check the engine before switching back
to a Git dependency.
