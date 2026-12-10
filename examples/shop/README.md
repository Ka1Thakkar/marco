# Example: shop

A small order-tracking app to try marco on. It is read, never run: a Prisma
schema with an `OrderStatus` enum, an Express API that moves orders between
states behind guards, and a React page whose buttons call that API.

```sh
cargo run -p marco -- export examples/shop --format markdown
cargo run -p marco-app -- examples/shop
```

marco finds two state machines: the order's lifecycle (`pending → paid →
shipped → delivered`, with `cancelled` and `refunded`), and the page's own
`saving` state. The Flow view follows each button through its API call and
route handler to the write that changes the order.
