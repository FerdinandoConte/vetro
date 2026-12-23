package dev.vetro.version;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * The APK's version, from the one place it is written: {@code [workspace.package]} in Cargo.toml (issue #29).
 * The app's build uses it, its unit tests compile it too, and CI runs it to check the built APK.
 *
 * <p>versionName is the Cargo version. Android refuses an update with a lower versionCode, so for X.Y.Z-preN the code
 * is {@code X*10_000_000 + Y*100_000 + Z*1_000 + N} (N from 1 to 998), and a final X.Y.Z takes 999 in N's place:
 * 0.1.0-pre1 (100001) &lt; 0.1.0-pre2 (100002) &lt; 0.1.0 (100999) &lt; 0.1.1-pre1 (101001). Limits: X up to 209,
 * Y and Z up to 99. 0.0.0 is the placeholder before the first release and keeps code 1.
 */
public final class AppVersion {
    private static final Pattern VERSION =
            Pattern.compile("(\\d{1,3})\\.(\\d{1,2})\\.(\\d{1,2})(?:-pre([1-9]\\d{0,2}))?");
    private static final Pattern VERSION_LINE = Pattern.compile("version\\s*=\\s*\"([^\"]*)\"\\s*(?:#.*)?");

    private AppVersion() {}

    public static String workspaceVersion(String cargoToml) {
        boolean inside = false;
        for (String line : cargoToml.split("\\R")) {
            if (line.startsWith("[")) {
                inside = line.trim().equals("[workspace.package]");
            } else if (inside) {
                Matcher m = VERSION_LINE.matcher(line.trim());
                if (m.matches()) {
                    return m.group(1);
                }
            }
        }
        throw new IllegalArgumentException("Cargo.toml has no version = \"...\" under [workspace.package]");
    }

    public static int versionCode(String version) {
        Matcher m = VERSION.matcher(version);
        if (m.matches()) {
            int major = Integer.parseInt(m.group(1));
            int minor = Integer.parseInt(m.group(2));
            int patch = Integer.parseInt(m.group(3));
            int pre = m.group(4) == null ? 999 : Integer.parseInt(m.group(4));
            boolean placeholder = major == 0 && minor == 0 && patch == 0;
            if (placeholder && m.group(4) == null) {
                return 1;
            }
            if (!placeholder && major <= 209 && (m.group(4) == null || pre <= 998)) {
                return major * 10_000_000 + minor * 100_000 + patch * 1_000 + pre;
            }
        }
        throw new IllegalArgumentException("Cargo.toml version \"" + version + "\" gives no Android versionCode: "
                + "use X.Y.Z or X.Y.Z-preN (X up to 209, Y and Z up to 99, N from 1 to 998; no pre-release of 0.0.0)");
    }

    /** Prints what {@code aapt2 dump badging} must show for the Cargo.toml given: {@code java AppVersion.java Cargo.toml}. */
    public static void main(String[] args) throws IOException {
        String version = workspaceVersion(Files.readString(Path.of(args[0])));
        System.out.println("versionCode='" + versionCode(version) + "' versionName='" + version + "'");
    }
}
