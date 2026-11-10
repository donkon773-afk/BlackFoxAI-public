package ai.blackfox.hub;

import java.net.URI;
import java.net.URISyntaxException;
import java.util.Locale;

/** Exact origin matching; never treat a suffix, user-info or escaped host as trusted. */
public final class HubAddress {
    private HubAddress() {}
    public static String normalize(String input, boolean debug) {
        String value = input == null ? "" : input.trim();
        if (value.length() > 2048 || value.isEmpty() || value.contains("\\"))
            throw new IllegalArgumentException("Укажите HTTPS-адрес хаба.");
        if (!value.contains("://")) value = "https://" + value;
        try {
            URI uri = new URI(value);
            String host = uri.getHost();
            String scheme = uri.getScheme().toLowerCase(Locale.ROOT);
            boolean localDebug = debug && "http".equals(scheme) &&
                    ("127.0.0.1".equals(host) || "localhost".equalsIgnoreCase(host));
            if (!("https".equals(scheme) || localDebug) || host == null || host.isEmpty() ||
                    uri.getRawUserInfo() != null || uri.getRawQuery() != null || uri.getRawFragment() != null ||
                    !(uri.getRawPath() == null || uri.getRawPath().isEmpty() || "/".equals(uri.getRawPath())) ||
                    uri.getPort() == 0 || uri.getPort() > 65535 || host.contains("%"))
                throw new IllegalArgumentException("Нужен адрес хаба: https://имя:порт, без пароля, пути и параметров.");
            int port = uri.getPort();
            if ((scheme.equals("https") && port == 443) || (scheme.equals("http") && port == 80)) port = -1;
            return new URI(scheme, null, host.toLowerCase(Locale.ROOT), port, "/", null, null).toASCIIString();
        } catch (URISyntaxException e) {
            throw new IllegalArgumentException("Не удалось прочитать адрес. Проверьте имя хаба и порт.");
        }
    }
    public static boolean sameOrigin(String base, String candidate) {
        try {
            URI a = new URI(base), b = new URI(candidate);
            return b.getRawUserInfo() == null && b.getHost() != null && !candidate.contains("\\") &&
                    a.getScheme().equalsIgnoreCase(b.getScheme()) && a.getHost().equalsIgnoreCase(b.getHost()) &&
                    effectivePort(a) == effectivePort(b);
        } catch (Exception e) { return false; }
    }
    public static boolean externalHttps(String value) {
        try {
            URI uri = new URI(value);
            return "https".equalsIgnoreCase(uri.getScheme()) && uri.getHost() != null &&
                    uri.getRawUserInfo() == null && !value.contains("\\");
        } catch (Exception e) { return false; }
    }
    private static int effectivePort(URI uri) {
        return uri.getPort() >= 0 ? uri.getPort() : ("https".equalsIgnoreCase(uri.getScheme()) ? 443 : 80);
    }
    public static String safeFileName(String name) {
        String clean = (name == null ? "" : name).replaceAll("[\\p{Cntrl}\\\\/:*?\"<>|]", "_");
        if (clean.trim().isEmpty() || clean.equals(".") || clean.equals("..")) clean = "blackfox-export";
        return clean.substring(0, Math.min(clean.length(), 120));
    }
}
