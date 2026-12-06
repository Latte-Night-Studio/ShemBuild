using System.Security.Cryptography;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace ShemBuild.Updates;

/// <summary>
/// Reads releases from the public GitHub repository and downloads the matching
/// per-user installer. The installer is verified against GitHub's SHA-256 digest
/// before it is handed to the user.
/// </summary>
public sealed class GitHubUpdateService : IDisposable
{
    public const string DefaultRepository = "Latte-Night-Studio/ShemBuild";
    private const string GitHubApiRoot = "https://api.github.com";
    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        PropertyNameCaseInsensitive = true
    };

    private readonly HttpClient _httpClient;
    private readonly bool _ownsHttpClient;
    private readonly string _repository;
    private readonly bool _includePrerelease;

    public GitHubUpdateService(
        HttpClient? httpClient = null,
        string repository = DefaultRepository,
        bool includePrerelease = true)
    {
        _httpClient = httpClient ?? new HttpClient { Timeout = Timeout.InfiniteTimeSpan };
        _ownsHttpClient = httpClient is null;
        _repository = repository;
        _includePrerelease = includePrerelease;
    }

    public async Task<UpdateCheckResult> CheckForUpdatesAsync(
        SemanticVersion currentVersion,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(currentVersion);
        using var timeoutCts = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        timeoutCts.CancelAfter(TimeSpan.FromSeconds(30));
        try
        {
            using var request = CreateRequest($"{GitHubApiRoot}/repos/{_repository}/releases?per_page=30");
            using var response = await _httpClient
                .SendAsync(request, HttpCompletionOption.ResponseHeadersRead, timeoutCts.Token)
                .ConfigureAwait(false);
            if (!response.IsSuccessStatusCode)
            {
                return new UpdateCheckResult(null, null, $"GitHub returned HTTP {(int)response.StatusCode}.");
            }

            await using var stream = await response.Content
                .ReadAsStreamAsync(timeoutCts.Token)
                .ConfigureAwait(false);
            var releases = await JsonSerializer
                .DeserializeAsync<List<GitHubRelease>>(stream, JsonOptions, timeoutCts.Token)
                .ConfigureAwait(false);
            if (releases is null)
            {
                return new UpdateCheckResult(null, null, "GitHub returned an empty release list.");
            }

            return SelectUpdate(releases, currentVersion);
        }
        catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested)
        {
            throw;
        }
        catch (OperationCanceledException)
        {
            return new UpdateCheckResult(null, null, "The update check timed out.");
        }
        catch (Exception exception) when (exception is HttpRequestException or JsonException or IOException)
        {
            return new UpdateCheckResult(null, null, exception.Message);
        }
    }

    public async Task<string> DownloadUpdateAsync(
        UpdateInfo update,
        string destinationDirectory,
        IProgress<double>? progress = null,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(update);
        ArgumentException.ThrowIfNullOrWhiteSpace(destinationDirectory);

        Directory.CreateDirectory(destinationDirectory);
        var fileName = $"ShemBuild-Setup-{update.Version}-win-x64.exe";
        var destination = Path.Combine(destinationDirectory, fileName);
        if (File.Exists(destination) &&
            await MatchesFileAsync(destination, update.Size, update.Sha256, cancellationToken).ConfigureAwait(false))
        {
            progress?.Report(1d);
            return destination;
        }

        var temporary = destination + ".tmp";
        try
        {
            progress?.Report(0d);
            using var request = CreateRequest(update.DownloadUri.AbsoluteUri);
            using var response = await _httpClient
                .SendAsync(request, HttpCompletionOption.ResponseHeadersRead, cancellationToken)
                .ConfigureAwait(false);
            response.EnsureSuccessStatusCode();

            var contentLength = response.Content.Headers.ContentLength;
            await using (var input = await response.Content
                             .ReadAsStreamAsync(cancellationToken)
                             .ConfigureAwait(false))
            await using (var output = new FileStream(
                             temporary,
                             FileMode.Create,
                             FileAccess.Write,
                             FileShare.None,
                             bufferSize: 81920,
                             FileOptions.Asynchronous | FileOptions.SequentialScan))
            {
                var buffer = new byte[81920];
                long totalRead = 0;
                int read;
                while ((read = await input.ReadAsync(buffer, cancellationToken).ConfigureAwait(false)) > 0)
                {
                    await output.WriteAsync(buffer.AsMemory(0, read), cancellationToken).ConfigureAwait(false);
                    totalRead += read;
                    var total = contentLength is > 0 ? contentLength.Value : update.Size;
                    if (total > 0)
                    {
                        progress?.Report(Math.Clamp((double)totalRead / total, 0d, 1d));
                    }
                }
            }

            var actualSize = new FileInfo(temporary).Length;
            if (actualSize != update.Size)
            {
                throw new UpdateException(
                    $"Downloaded installer size {actualSize} does not match the expected {update.Size} bytes.");
            }

            var actualHash = await ComputeSha256Async(temporary, cancellationToken).ConfigureAwait(false);
            if (!actualHash.Equals(update.Sha256, StringComparison.OrdinalIgnoreCase))
            {
                throw new UpdateException("Downloaded installer failed SHA-256 verification.");
            }

            File.Move(temporary, destination, overwrite: true);
            progress?.Report(1d);
            return destination;
        }
        finally
        {
            try
            {
                if (File.Exists(temporary))
                {
                    File.Delete(temporary);
                }
            }
            catch (IOException)
            {
            }
            catch (UnauthorizedAccessException)
            {
            }
        }
    }

    public void Dispose()
    {
        if (_ownsHttpClient)
        {
            _httpClient.Dispose();
        }
    }

    private UpdateCheckResult SelectUpdate(
        IEnumerable<GitHubRelease> releases,
        SemanticVersion currentVersion)
    {
        UpdateInfo? best = null;
        SemanticVersion? latest = null;

        foreach (var release in releases)
        {
            if (release.Draft || string.IsNullOrWhiteSpace(release.TagName))
            {
                continue;
            }

            if (!SemanticVersion.TryParse(release.TagName, out var version))
            {
                continue;
            }

            if (!_includePrerelease && release.Prerelease)
            {
                continue;
            }

            if (latest is null || version > latest)
            {
                latest = version;
            }

            if (version <= currentVersion)
            {
                continue;
            }

            var expectedAssetName = $"ShemBuild-Setup-{version}-win-x64.exe";
            var asset = release.Assets?.FirstOrDefault(asset =>
                string.Equals(asset.Name, expectedAssetName, StringComparison.OrdinalIgnoreCase));
            if (asset is null ||
                asset.Size <= 0 ||
                string.IsNullOrWhiteSpace(asset.BrowserDownloadUrl) ||
                !Uri.TryCreate(asset.BrowserDownloadUrl, UriKind.Absolute, out var downloadUri) ||
                downloadUri.Scheme != Uri.UriSchemeHttps ||
                !downloadUri.Host.Equals("github.com", StringComparison.OrdinalIgnoreCase))
            {
                continue;
            }

            var sha256 = ParseSha256Digest(asset.Digest);
            if (sha256 is null)
            {
                continue;
            }

            var info = new UpdateInfo(
                version,
                release.TagName.Trim(),
                string.IsNullOrWhiteSpace(release.Name) ? release.TagName.Trim() : release.Name.Trim(),
                release.Body ?? string.Empty,
                downloadUri,
                asset.Size,
                sha256,
                release.Prerelease,
                release.PublishedAt);

            if (best is null || version > best.Version)
            {
                best = info;
            }
        }

        return new UpdateCheckResult(best, latest, null);
    }

    private static string? ParseSha256Digest(string? digest)
    {
        const string prefix = "sha256:";
        if (string.IsNullOrWhiteSpace(digest) ||
            !digest.StartsWith(prefix, StringComparison.OrdinalIgnoreCase))
        {
            return null;
        }

        var hash = digest[prefix.Length..].Trim();
        return hash.Length == 64 && hash.All(Uri.IsHexDigit)
            ? hash.ToLowerInvariant()
            : null;
    }

    private static HttpRequestMessage CreateRequest(string uri)
    {
        var request = new HttpRequestMessage(HttpMethod.Get, uri);
        request.Headers.UserAgent.ParseAdd("ShemBuild-Updater/1.0");
        request.Headers.Accept.ParseAdd("application/vnd.github+json");
        request.Headers.Add("X-GitHub-Api-Version", "2022-11-28");
        return request;
    }

    private static async Task<bool> MatchesFileAsync(
        string path,
        long expectedSize,
        string expectedSha256,
        CancellationToken cancellationToken)
    {
        try
        {
            if (new FileInfo(path).Length != expectedSize)
            {
                return false;
            }

            var hash = await ComputeSha256Async(path, cancellationToken).ConfigureAwait(false);
            return hash.Equals(expectedSha256, StringComparison.OrdinalIgnoreCase);
        }
        catch (IOException)
        {
            return false;
        }
        catch (UnauthorizedAccessException)
        {
            return false;
        }
    }

    private static async Task<string> ComputeSha256Async(string path, CancellationToken cancellationToken)
    {
        await using var stream = new FileStream(
            path,
            FileMode.Open,
            FileAccess.Read,
            FileShare.Read,
            bufferSize: 81920,
            FileOptions.Asynchronous | FileOptions.SequentialScan);
        var hash = await SHA256.HashDataAsync(stream, cancellationToken).ConfigureAwait(false);
        return Convert.ToHexString(hash).ToLowerInvariant();
    }

    private sealed class GitHubRelease
    {
        [JsonPropertyName("tag_name")]
        public string? TagName { get; set; }

        [JsonPropertyName("name")]
        public string? Name { get; set; }

        [JsonPropertyName("body")]
        public string? Body { get; set; }

        [JsonPropertyName("draft")]
        public bool Draft { get; set; }

        [JsonPropertyName("prerelease")]
        public bool Prerelease { get; set; }

        [JsonPropertyName("published_at")]
        public DateTimeOffset? PublishedAt { get; set; }

        [JsonPropertyName("assets")]
        public List<GitHubAsset>? Assets { get; set; }
    }

    private sealed class GitHubAsset
    {
        [JsonPropertyName("name")]
        public string? Name { get; set; }

        [JsonPropertyName("browser_download_url")]
        public string? BrowserDownloadUrl { get; set; }

        [JsonPropertyName("size")]
        public long Size { get; set; }

        [JsonPropertyName("digest")]
        public string? Digest { get; set; }
    }
}
