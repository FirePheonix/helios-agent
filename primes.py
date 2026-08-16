def sieve_of_eratosthenes(n):
    """
    Find all prime numbers up to n using the Sieve of Eratosthenes algorithm.
    
    Args:
        n: The upper limit (inclusive)
    
    Returns:
        A list of all prime numbers up to and including n
    """
    if n < 2:
        return []
    
    # Create a boolean array "is_prime" and initialize all entries as True
    is_prime = [True] * (n + 1)
    is_prime[0] = is_prime[1] = False  # 0 and 1 are not prime
    
    # Start with the smallest prime number, 2
    p = 2
    while p * p <= n:
        # If is_prime[p] is not changed, then it is a prime
        if is_prime[p]:
            # Mark all multiples of p as not prime
            for i in range(p * p, n + 1, p):
                is_prime[i] = False
        p += 1
    
    # Collect all numbers that are still marked as prime
    primes = [num for num in range(2, n + 1) if is_prime[num]]
    return primes


if __name__ == "__main__":
    n = 100
    primes = sieve_of_eratosthenes(n)
    
    print(f"Prime numbers up to {n}:")
    print(primes)
    print(f"\nTotal count: {len(primes)} primes found")
