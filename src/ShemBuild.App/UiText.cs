using System.Globalization;

namespace ShemBuild.App;

internal static class UiText
{
    // The app ships Ukrainian and English. Windows cultures outside those two
    // languages fall back to English rather than to an unrelated translation.
    public static bool IsEnglish => !CultureInfo.CurrentUICulture.TwoLetterISOLanguageName
        .Equals("uk", StringComparison.OrdinalIgnoreCase);

    public static string Get(string ukrainian, string english) => IsEnglish ? english : ukrainian;
}
