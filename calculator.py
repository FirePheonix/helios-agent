"""
Simple calculator module for basic arithmetic operations.
"""

from typing import Union


class CalculatorError(Exception):
    """Base exception for calculator operations."""
    pass


class InvalidOperationError(CalculatorError):
    """Raised when an unsupported operation is requested."""
    pass


class DivisionByZeroError(CalculatorError):
    """Raised when attempting to divide by zero."""
    pass


def calc(x: Union[int, float], y: Union[int, float], op: str) -> Union[int, float]:
    """
    Perform a basic arithmetic calculation.
    
    Args:
        x: The first operand (number).
        y: The second operand (number).
        op: The operation to perform ('add', 'sub', 'mul', 'div').
    
    Returns:
        The result of the calculation.
    
    Raises:
        InvalidOperationError: If the operation is not supported.
        DivisionByZeroError: If attempting to divide by zero.
        TypeError: If operands are not numeric types.
    """
    if not isinstance(x, (int, float)) or not isinstance(y, (int, float)):
        raise TypeError(f"Operands must be numeric. Got {type(x).__name__} and {type(y).__name__}")
    
    if op == 'add':
        return x + y
    elif op == 'sub':
        return x - y
    elif op == 'mul':
        return x * y
    elif op == 'div':
        if y == 0:
            raise DivisionByZeroError("Cannot divide by zero")
        return x / y
    else:
        raise InvalidOperationError(f"Unsupported operation: '{op}'. Use 'add', 'sub', 'mul', or 'div'")


if __name__ == "__main__":
    # Test cases
    try:
        print(calc(10, 2, 'div'))
    except CalculatorError as e:
        print(f"Error: {e}")
    
    try:
        print(calc(5, 0, 'div'))
    except CalculatorError as e:
        print(f"Error: {e}")
    
    try:
        print(calc(3, 4, 'add'))
    except CalculatorError as e:
        print(f"Error: {e}")
