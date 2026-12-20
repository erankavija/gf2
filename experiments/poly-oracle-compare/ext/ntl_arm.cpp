// Answers the fixture on stdin with NTL zz_pX; see ../README.md.
#include <NTL/lzz_pX.h>
#include <cstdlib>
#include <iostream>
#include <string>
using namespace NTL;

static void die(const char *what) {
    std::cerr << "ntl_arm: " << what << "\n";
    std::exit(1);
}

static vec_zz_p read_vec() {
    long len;
    if (!(std::cin >> len) || len < 0)
        die("bad vector length");
    vec_zz_p v;
    v.SetLength(len);
    for (long i = 0; i < len; i++) {
        unsigned long c;
        if (!(std::cin >> c))
            die("bad coefficient");
        v[i] = to_zz_p((long)c);
    }
    return v;
}

static zz_pX read_poly() {
    vec_zz_p v = read_vec();
    zz_pX f;
    for (long i = 0; i < v.length(); i++)
        SetCoeff(f, i, v[i]);
    return f;
}

static void write_vec(const vec_zz_p &v) {
    std::cout << ' ' << v.length();
    for (long i = 0; i < v.length(); i++)
        std::cout << ' ' << rep(v[i]);
}

static void write_poly(const zz_pX &f) {
    long len = deg(f) + 1;
    std::cout << ' ' << len;
    for (long i = 0; i < len; i++)
        std::cout << ' ' << rep(coeff(f, i));
}

int main() {
    std::string id, op;
    long p;
    while (std::cin >> id >> p >> op) {
        zz_pPush push(p);
        std::cout << id;
        if (op == "mul") {
            zz_pX a = read_poly(), b = read_poly();
            write_poly(a * b);
        } else if (op == "divrem") {
            zz_pX a = read_poly(), b = read_poly(), q, r;
            DivRem(q, r, a, b);
            write_poly(q);
            write_poly(r);
        } else if (op == "eval") {
            zz_pX f = read_poly();
            vec_zz_p xs = read_vec(), ys;
            ys.SetLength(xs.length());
            for (long i = 0; i < xs.length(); i++)
                ys[i] = eval(f, xs[i]);
            write_vec(ys);
        } else if (op == "invser") {
            // The precision is an integer, not a residue.
            zz_pX f = read_poly(), g;
            long one, k;
            if (!(std::cin >> one >> k) || one != 1 || k < 0)
                die("bad precision");
            if (k > 0)
                InvTrunc(g, f, k);
            write_poly(g);
        } else if (op == "interp") {
            vec_zz_p xs = read_vec(), ys = read_vec();
            if (xs.length() != ys.length())
                die("point count mismatch");
            zz_pX f;
            if (xs.length() > 0)
                interpolate(f, xs, ys);
            write_poly(f);
        } else {
            die("unknown operation");
        }
        std::cout << '\n';
    }
    return 0;
}
