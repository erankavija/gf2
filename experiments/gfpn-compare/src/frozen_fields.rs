// Each row supplies both the runtime descriptor and the compile-time carrier.
fields! {
    ALL {
        F7D2, C7D2, "7^2", 7, 2, [3, 6];
        F7D3, C7D3, "7^3", 7, 3, [4, 0, 6];
        F31D2, C31D2, "31^2", 31, 2, [3, 29];
        F3D5, C3D5, "3^5", 3, 5, [1, 2, 0, 0, 0];
        M31D2, CM31D2, "(2^31-1)^2", 2147483647, 2, [1, 0];
        P62D2, CP62D2, "p62^2", 4611686018427387847, 2, [2, 1];
        P62D4, CP62D4, "p62^4", 4611686018427387847, 4, [2, 1, 0, 0];
    }
}
