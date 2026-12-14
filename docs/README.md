# qsh qrate

`register::prepare_zero[n]` allocates a zero-initialized `Q<Bits<n>>`.
`register::measure_all[n]` consumes that register and returns `Bits<n>` in register
coordinate order. The shell uses the standard-library `std::transform::qft`
between those operations.

<!-- qlirgo-example {"id":"measure-zero-register","edition":"2026","expect":"run","files":["demo.qli"],"entry":"demo::zero_register","bits":"00"} -->
```qli
use register::{measure_all, prepare_zero};

pub observe fn zero_register() -> Bits<2> {
    measure_all[2](prepare_zero[2]())
}
```

To run the complete QFT pipeline from the repository root, use
`cargo run -- examples/qft.qsh` with `QLEISLI_KERNEL` set to the Qleisli 0.3.1
native checker.
