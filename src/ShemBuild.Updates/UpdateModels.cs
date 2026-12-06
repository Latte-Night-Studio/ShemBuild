namespace ShemBuild.Updates;

public sealed record UpdateInfo(
    SemanticVersion Version,
    string Tag,
    string Name,
    string Notes,
    Uri DownloadUri,
    long Size,
    string Sha256,
    bool IsPrerelease,
    DateTimeOffset? PublishedAt);

public sealed record UpdateCheckResult(
    UpdateInfo? Update,
    SemanticVersion? LatestVersion,
    string? Error)
{
    public bool IsUpdateAvailable => Update is not null;
}

public sealed class UpdateException(string message) : Exception(message);
