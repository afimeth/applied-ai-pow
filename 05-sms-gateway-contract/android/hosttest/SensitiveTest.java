import java.nio.file.*;
import java.util.regex.*;

/** Host JVM test: android/src/n4/sms/Sensitive.java against vectors/classifier.json (no deps). */
public class SensitiveTest {
    public static void main(String[] a) throws Exception {
        String js = new String(Files.readAllBytes(Paths.get(a[0])), "UTF-8");
        Matcher m = Pattern.compile("\\{\"addr\": \"([^\"]*)\", \"body\": \"([^\"]*)\", \"sensitive\": (true|false)\\}").matcher(js);
        int n = 0, bad = 0;
        while (m.find()) {
            n++;
            boolean got = n4.sms.Sensitive.isSensitive(m.group(2), m.group(1));
            if (got != Boolean.parseBoolean(m.group(3))) { bad++; System.out.println("BAD " + m.group(2)); }
        }
        System.out.println("java classifier vectors: " + n + " run, " + bad + " failed");
        if (bad > 0 || n == 0) System.exit(1);
    }
}
