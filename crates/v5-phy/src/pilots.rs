//! PN pilot symbols (spec section 5) and CTRL sync symbols (section 6):
//! xorshift64* generator seeded by profile, QPSK at the outer-ring radius,
//! one fixed pilot template per profile superframe.
