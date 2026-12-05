// Target-specific compatibility checks: print() and state changes from
// user-defined global functions. Silence on an unverified profile is not proof
// that the simulator accepts or safely executes either construct.
advance_state()
{
    state next;
}

default
{
    state_entry()
    {
        print("target compatibility probe");
        advance_state();
    }
}

state next
{
    state_entry()
    {
        llOwnerSay("state transition completed");
    }
}
