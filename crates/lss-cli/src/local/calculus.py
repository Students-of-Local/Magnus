"""Formal operations on one real variable, with explicit AST construction."""
import ast
import json
import operator
import os
import signal
import sys
import threading
import warnings


def expression(node, sym, x, weight=1):
    if weight > 100:
        raise ValueError
    def child(part, multiplier=1):
        value = expression(part, sym, x, weight * multiplier)
        if value.has(sym.zoo, sym.nan, sym.oo, -sym.oo):
            raise ValueError
        return value

    match node:
        case ast.Name(id="x"):
            return x
        case ast.Constant(value=n) if type(n) is int and 0 <= n <= 100_000:
            return sym.Integer(n)
        case ast.UnaryOp(op=ast.USub(), operand=value):
            return -child(value)
        case ast.BinOp(left=a, op=ast.Pow(), right=ast.Constant(value=n)) if type(n) is int and 0 <= n <= 10:
            # Charge for all nested exponents before constructing the base.
            return child(a, max(1, n)) ** n
        case ast.BinOp(left=a, op=op, right=b):
            fn = {ast.Add: operator.add, ast.Sub: operator.sub, ast.Mult: operator.mul,
                  ast.Div: operator.truediv}[type(op)]
            return fn(child(a), child(b))
        case ast.Call(func=ast.Name(id=name), args=[arg], keywords=[]):
            fn = dict(sin=sym.sin, cos=sym.cos, exp=sym.exp, log=sym.log, sqrt=sym.sqrt)[name]
            return fn(child(arg, 3))
    raise ValueError


def main(action, text):
    if len(text) > 160 or not text.isascii():
        raise ValueError
    tree = ast.parse(text, mode="eval")
    if sum(1 for _ in ast.walk(tree)) > 54:
        raise ValueError
    import sympy as sym

    x = sym.Symbol("x", real=True)
    f = expression(tree.body, sym, x)
    invalid = (sym.zoo, sym.nan, sym.oo, -sym.oo, sym.Integral)
    if f.has(*invalid):
        raise ValueError
    result = {"expression": str(f), "domain": "Formal result for real x. Check singularities and branches."}
    match action:
        case "diff":
            g = sym.diff(f, x)
        case "factor":
            g = sym.factor(f)
        case "series":
            g = sym.series(f, x, 0, 7)
        case "integrate":
            g = sym.integrate(f, x)
            if g.has(*invalid) or sym.simplify(sym.diff(g, x) - f) != 0:
                raise ValueError
            result.update(derivative_verified=True, constant="Add a constant on each interval.")
        case _:
            raise ValueError
    if g.has(*invalid) or len(result["expression"]) > 4096 or len(str(g)) > 4096:
        raise ValueError
    return dict(result, result=str(g))


def timeout():
    os.write(1, b'{"error":"Calculation timed out"}\n')
    os._exit(2)


if __name__ == "__main__":
    # The OS can stop a native operation even if the timer thread cannot run.
    if hasattr(signal, "SIGALRM"):
        signal.signal(signal.SIGALRM, signal.SIG_DFL)
        signal.alarm(10)
    timer = threading.Timer(10 - 0.1, timeout)
    timer.daemon = True
    timer.start()
    try:
        if sys.platform.startswith("linux"):
            import resource
            soft, hard = resource.getrlimit(resource.RLIMIT_AS)
            if soft == resource.RLIM_INFINITY or soft > 1536 << 20:
                resource.setrlimit(resource.RLIMIT_AS, (1536 << 20, hard))
        warnings.simplefilter("ignore")
        output = json.dumps(main(*sys.argv[1:]))
    except ImportError:
        print('{"error":"Missing SymPy dependency"}')
        sys.exit(2)
    except Exception:
        print('{"error":"Unsupported expression, result or calculation limit"}')
        sys.exit(2)
    finally:
        timer.cancel()
    print(output)
