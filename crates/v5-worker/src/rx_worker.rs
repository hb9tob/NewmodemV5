//! RX worker: capture stream -> overlapping analysis windows -> stateless
//! PHY decode -> session store. Carries only the SFO/CFO hint across windows.
