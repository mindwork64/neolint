// Keep this independent from the state-change probe. Mono is expected to
// reject print() during compilation; LSO/Luau may fail only at runtime.
default
{
    state_entry()
    {
        print("NEOLINT-PRINT-PROBE");
        llOwnerSay("NEOLINT-PRINT-RETURNED");
    }
}
