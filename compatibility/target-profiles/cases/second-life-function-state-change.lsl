// Isolated probe for a state transition issued from a global user function.
advance_state()
{
    state next;
}

default
{
    state_entry()
    {
        advance_state();
        llOwnerSay("NEOLINT-STATE-TRANSITION-FAILED");
    }
}

state next
{
    state_entry()
    {
        llOwnerSay("NEOLINT-STATE-TRANSITION-OK");
    }
}
