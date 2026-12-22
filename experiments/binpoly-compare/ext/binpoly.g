# One compressed GF(2) call on a binary fixture; prints `<ns> <length> <coefficients>`.
# Reading and compression stay outside the timed call.
BindGlobal("BinaryMatrixArm", function(op, path)
    local fn, f, vals, a, line, row, t, p, ns, coeffs;
    if op = "charpoly" then fn := CharacteristicPolynomial;
    elif op = "minpoly" then fn := MinimalPolynomial;
    else Error("unknown operation"); fi;
    f := InputTextFile(path);
    vals := [Zero(GF(2)), One(GF(2))];
    a := [];
    line := ReadLine(f);
    while line <> fail do
        row := List(Chomp(line), c -> vals[IntChar(c) - 47]);
        ConvertToVectorRep(row, 2);
        Add(a, row);
        line := ReadLine(f);
    od;
    CloseStream(f);
    if ForAny(a, row -> Length(row) <> Length(a)) then Error("fixture is not square"); fi;
    ConvertToMatrixRep(a, 2);
    MakeImmutable(a);
    if not IsGF2MatrixRep(a) then Error("expected compressed GF(2)"); fi;
    Reset(GlobalMersenneTwister, 12345);
    t := NanosecondsSinceEpoch();
    p := fn(a);
    ns := NanosecondsSinceEpoch() - t;
    coeffs := CoefficientsOfUnivariatePolynomial(p);
    SetPrintFormattingStatus("*stdout*", false);
    Print(ns, " ", Length(coeffs), " ",
          JoinStringsWithSeparator(List(coeffs, c -> String(IntFFE(c))), ""), "\n");
end);
