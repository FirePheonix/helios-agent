import urllib.request
import urllib.parse
import json

def fetch_top_python_repos():
    """
    Fetch the top 5 most starred Python repositories from GitHub.
    """
    # GitHub API endpoint
    base_url = "https://api.github.com/search/repositories"
    
    # Query parameters
    params = {
        'q': 'language:python sort:stars',
        'per_page': 5,
        'sort': 'stars',
        'order': 'desc'
    }
    
    # Build the URL with query parameters
    query_string = urllib.parse.urlencode(params)
    url = f"{base_url}?{query_string}"
    
    # Make the request
    try:
        request = urllib.request.Request(url)
        request.add_header('User-Agent', 'Python-GitHub-Client')
        
        with urllib.request.urlopen(request) as response:
            data = json.loads(response.read().decode('utf-8'))
            
            # Check if the request was successful
            if 'items' in data:
                repos = data['items']
                print("Top 5 Most Starred Python Repositories on GitHub\n")
                print("=" * 80)
                
                for idx, repo in enumerate(repos, 1):
                    name = repo['full_name']
                    stars = repo['stargazers_count']
                    description = repo['description'] or "No description provided"
                    
                    print(f"\n{idx}. {name}")
                    print(f"   Stars: {stars:,}")
                    print(f"   Description: {description}")
                
                print("\n" + "=" * 80)
            else:
                print("Error: Unexpected response format")
                print(json.dumps(data, indent=2))
    
    except urllib.error.URLError as e:
        print(f"Network error: {e}")
    except json.JSONDecodeError as e:
        print(f"JSON decoding error: {e}")
    except Exception as e:
        print(f"An error occurred: {e}")

if __name__ == "__main__":
    fetch_top_python_repos()
