# Authenticated history encodings

The harness includes the domain framing and exact-input check used by the
shipped proof decoders. It proves that stripping a domain recovers the body,
that framing is injective within a domain, and that decoding requires consuming
the complete input. Rust tests check wire layouts and domain separation.
