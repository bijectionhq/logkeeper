# Time stamp bounds

The harness includes the production bound check called after challenge,
signature, and verified-roster checks. It requires more than `f` valid
intervals from distinct keepers. The result is the minimum lower bound
and maximum upper bound across those inputs. The verifier retains the
individual authenticated intervals alongside this combined interval.

The stamp handler has only a clock sample, keeper ID, challenge, and
signing capability as inputs. In the Lean model, this operation has no
effect on the stream map.
