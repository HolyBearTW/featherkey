using System.Text.Json;
using System.Text.Json.Serialization;
namespace Shanjie_UI.Models;

// Compile-time JSON metadata: reflection-based serialization is off (Shanjie.UI.csproj), so every type read or
// written must be listed in the context whose options it uses.

/// Model lists, release lists and receipts: snake_case names, read case-insensitively.
[JsonSourceGenerationOptions(PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower, PropertyNameCaseInsensitive = true)]
[JsonSerializable(typeof(MirrorManifest))]
[JsonSerializable(typeof(Compatibility))]
[JsonSerializable(typeof(ModelSources))]
[JsonSerializable(typeof(ModelSpec))]
[JsonSerializable(typeof(List<ModelSpec>))]
[JsonSerializable(typeof(List<Release>))]
[JsonSerializable(typeof(ModelList))]
[JsonSerializable(typeof(string[]))]
internal sealed partial class ModelJson : JsonSerializerContext;

/// The contributor list (JsonSerializerDefaults.Web: camelCase, case-insensitive).
[JsonSourceGenerationOptions(JsonSerializerDefaults.Web)]
[JsonSerializable(typeof(ContributorCatalog))]
internal sealed partial class WebJson : JsonSerializerContext;

/// Native results read with the default options.
[JsonSerializable(typeof(Dictionary<string, Dictionary<string, string>>))]
[JsonSerializable(typeof(Dictionary<string, uint>))]
internal sealed partial class NativeJson : JsonSerializerContext;
