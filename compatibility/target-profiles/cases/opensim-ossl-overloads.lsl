// Compile-time surface check only. OSSL region permissions are a separate
// runtime/security concern and must not be inferred from catalogue presence.
default
{
    state_entry()
    {
        integer float_match = osApproxEquals(1.0, 2.0, 0.01);
        integer vector_match = osApproxEquals(<0, 0, 0>, <1, 1, 1>);
        rotation rotation_result = osSlerp(ZERO_ROTATION, ZERO_ROTATION, 0.5);
        vector vector_result = osSlerp(ZERO_VECTOR, <1, 1, 1>, 0.5);
    }
}
