using System.Globalization;
using System.Resources;

[assembly: NeutralResourcesLanguage("en")]

namespace RemoteDebugger.Core;

/// <summary>English is the neutral resource language.</summary>
public static partial class UiText
{
#if RD_NATIVE_DESKTOP
    // Keep only strings already requested by managed controls. Live language
    // changes may re-enter through an existing asynchronous continuation.
    private static readonly System.Collections.Concurrent.ConcurrentDictionary<(string Key, string Language), string> Labels = new();
    public static string Get(string key, CultureInfo? culture = null) =>
        Labels.GetOrAdd((key, (culture ?? UiCulture.ApplicationLanguage ?? CultureInfo.CurrentUICulture).Name),
            static label => NativePreferences.Read(new { op = "text", key = label.Key, value = label.Language }));
#else
    private static readonly ResourceManager Resources = new(
        "RemoteDebugger.Core.Localization.Strings", typeof(UiText).Assembly);

    public static string Get(string key, CultureInfo? culture = null) =>
        Resources.GetString(key, UiCulture.Resolve(culture ?? UiCulture.ApplicationLanguage ?? CultureInfo.CurrentUICulture))
        ?? throw new MissingManifestResourceException($"Missing UI resource: {key}");
#endif

    // Keep the user's regional number/date formats, independently of UI language.
    public static string Format(string template, params object?[] arguments) =>
        string.Format(CultureInfo.CurrentCulture, template, arguments);
}
