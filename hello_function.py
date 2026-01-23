#!/usr/bin/env python3
"""Hello World script with a function"""

def greet(name="World"):
    """Greet someone by name"""
    return f"Hello, {name}!"

if __name__ == "__main__":
    print(greet())
    print(greet("Python"))
