// Isolated probe for the historical direct if-then state change inside a global function.
advance_state(integer condition)
{
    if (condition) state next;
}

default
{
    state_entry()
    {
        advance_state(TRUE);
        llOwnerSay("NEOLINT-IF-STATE-FAILED");
    }
}

state next
{
    state_entry()
    {
        llOwnerSay("NEOLINT-IF-STATE-OK");
    }
}
