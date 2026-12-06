using System.Globalization;

namespace ShemBuild.Updates;

/// <summary>
/// Minimal Semantic Version 2.0 implementation used to compare release tags.
/// Build metadata is ignored; prerelease identifiers follow SemVer precedence.
/// </summary>
public sealed class SemanticVersion : IComparable<SemanticVersion>, IEquatable<SemanticVersion>
{
    public SemanticVersion(int major, int minor, int patch, IReadOnlyList<string>? prerelease = null)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(major);
        ArgumentOutOfRangeException.ThrowIfNegative(minor);
        ArgumentOutOfRangeException.ThrowIfNegative(patch);

        Major = major;
        Minor = minor;
        Patch = patch;
        Prerelease = prerelease ?? [];
        if (Prerelease.Any(identifier => string.IsNullOrEmpty(identifier)))
        {
            throw new ArgumentException("Prerelease identifiers cannot be empty.", nameof(prerelease));
        }
    }

    public int Major { get; }
    public int Minor { get; }
    public int Patch { get; }
    public IReadOnlyList<string> Prerelease { get; }
    public bool IsPrerelease => Prerelease.Count > 0;

    public static bool TryParse(string? value, out SemanticVersion version)
    {
        version = null!;
        if (string.IsNullOrWhiteSpace(value))
        {
            return false;
        }

        var text = value.Trim();
        if (text.StartsWith('v') || text.StartsWith('V'))
        {
            text = text[1..];
        }

        var buildStart = text.IndexOf('+');
        if (buildStart >= 0)
        {
            text = text[..buildStart];
        }

        var prerelease = new List<string>();
        var prereleaseStart = text.IndexOf('-');
        if (prereleaseStart >= 0)
        {
            var prereleaseText = text[(prereleaseStart + 1)..];
            text = text[..prereleaseStart];
            if (prereleaseText.Length == 0)
            {
                return false;
            }

            foreach (var identifier in prereleaseText.Split('.'))
            {
                if (!IsValidIdentifier(identifier))
                {
                    return false;
                }

                prerelease.Add(identifier);
            }
        }

        var coreParts = text.Split('.');
        if (coreParts.Length is < 1 or > 3)
        {
            return false;
        }

        var numbers = new int[3];
        for (var index = 0; index < coreParts.Length; index++)
        {
            if (!int.TryParse(coreParts[index], NumberStyles.None, CultureInfo.InvariantCulture, out numbers[index]) ||
                numbers[index] < 0)
            {
                return false;
            }
        }

        version = new SemanticVersion(numbers[0], numbers[1], numbers[2], prerelease);
        return true;
    }

    public int CompareTo(SemanticVersion? other)
    {
        if (other is null)
        {
            return 1;
        }

        var comparison = Major.CompareTo(other.Major);
        if (comparison != 0) return comparison;

        comparison = Minor.CompareTo(other.Minor);
        if (comparison != 0) return comparison;

        comparison = Patch.CompareTo(other.Patch);
        if (comparison != 0) return comparison;

        if (Prerelease.Count == 0 && other.Prerelease.Count == 0) return 0;
        if (Prerelease.Count == 0) return 1;
        if (other.Prerelease.Count == 0) return -1;

        var count = Math.Min(Prerelease.Count, other.Prerelease.Count);
        for (var index = 0; index < count; index++)
        {
            var left = Prerelease[index];
            var right = other.Prerelease[index];
            var leftIsNumeric = long.TryParse(left, NumberStyles.None, CultureInfo.InvariantCulture, out var leftNumber);
            var rightIsNumeric = long.TryParse(right, NumberStyles.None, CultureInfo.InvariantCulture, out var rightNumber);

            if (leftIsNumeric && rightIsNumeric)
            {
                comparison = leftNumber.CompareTo(rightNumber);
            }
            else if (leftIsNumeric)
            {
                comparison = -1;
            }
            else if (rightIsNumeric)
            {
                comparison = 1;
            }
            else
            {
                comparison = string.Compare(left, right, StringComparison.Ordinal);
            }

            if (comparison != 0) return comparison;
        }

        return Prerelease.Count.CompareTo(other.Prerelease.Count);
    }

    public bool Equals(SemanticVersion? other) => CompareTo(other) == 0;

    public override bool Equals(object? obj) => obj is SemanticVersion other && Equals(other);

    public override int GetHashCode()
    {
        var hash = new HashCode();
        hash.Add(Major);
        hash.Add(Minor);
        hash.Add(Patch);
        foreach (var identifier in Prerelease)
        {
            hash.Add(identifier, StringComparer.Ordinal);
        }

        return hash.ToHashCode();
    }

    public override string ToString()
    {
        var core = $"{Major}.{Minor}.{Patch}";
        return Prerelease.Count == 0 ? core : core + "-" + string.Join('.', Prerelease);
    }

    public static bool operator <(SemanticVersion left, SemanticVersion right) => left.CompareTo(right) < 0;
    public static bool operator >(SemanticVersion left, SemanticVersion right) => left.CompareTo(right) > 0;
    public static bool operator <=(SemanticVersion left, SemanticVersion right) => left.CompareTo(right) <= 0;
    public static bool operator >=(SemanticVersion left, SemanticVersion right) => left.CompareTo(right) >= 0;

    private static bool IsValidIdentifier(string identifier) =>
        identifier.Length > 0 &&
        identifier.All(character =>
            char.IsAsciiLetterOrDigit(character) || character == '-');
}
