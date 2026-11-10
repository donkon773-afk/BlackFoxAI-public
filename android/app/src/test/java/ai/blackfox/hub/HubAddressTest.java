package ai.blackfox.hub;

import org.junit.Test;
import static org.junit.Assert.*;

public class HubAddressTest {
    @Test public void normalizesHttpsAndPorts(){
        assertEquals("https://hub.example:8765/",HubAddress.normalize("  hub.example:8765  ",false));
        assertEquals("https://hub.example/",HubAddress.normalize("HTTPS://HUB.EXAMPLE:443/",false));
        assertEquals("https://[::1]:8765/",HubAddress.normalize("https://[::1]:8765",false));
    }
    @Test public void rejectsNonOriginsAndCredentials(){
        String[] bad={"", "http://hub.example", "https://admin:password@hub.example", "https://hub.example/path", "https://hub.example?token=secret", "https://hub.example/#chat", "https://hub.example:0", "https://hub.example:65536", "https://hub.example\\@attacker.example", "https://%68ub.example", "javascript:alert(1)", "file:///data/data", "https://hub.example\n.attacker.example"};
        for(String value:bad)try{HubAddress.normalize(value,false);fail("Accepted "+value);}catch(IllegalArgumentException expected){}
    }
    @Test public void allowsHttpOnlyForDebugLoopback(){
        assertEquals("http://127.0.0.1:59035/",HubAddress.normalize("http://127.0.0.1:59035",true));
        for(String value:new String[]{"http://127.0.0.1:59035", "http://localhost"})try{HubAddress.normalize(value,false);fail();}catch(IllegalArgumentException expected){}
        try{HubAddress.normalize("http://192.168.1.1",true);fail();}catch(IllegalArgumentException expected){}
    }
    @Test public void checksSchemeHostAndPort(){
        String base="https://hub.example:8765/";
        assertTrue(HubAddress.sameOrigin(base,"https://HUB.EXAMPLE:8765/api/file?id=123"));
        for(String url:new String[]{"http://hub.example:8765/", "https://hub.example/", "https://hub.example.attacker:8765/", "https://hub.example@attacker:8765/", "https://attacker@hub.example:8765/", "javascript://hub.example:8765", "//hub.example:8765/", "https://hub.example:8765\\@attacker/", "data:text/html,hello"})assertFalse(url,HubAddress.sameOrigin(base,url));
        assertTrue(HubAddress.sameOrigin("https://hub.example/","https://hub.example:443/file"));
    }
    @Test public void rejectsExternalIntentsAndUserInfo(){
        assertTrue(HubAddress.externalHttps("https://example.org/doc#start"));
        for(String url:new String[]{"intent://settings", "tel:123", "https://user:secret@example.org", "file:///sdcard/file", "javascript:alert(1)", "http://example.org"})assertFalse(HubAddress.externalHttps(url));
    }
    @Test public void sanitizesDownloadNames(){
        assertEquals("blackfox-export",HubAddress.safeFileName(".."));
        assertEquals("_private_file_.md",HubAddress.safeFileName("/private\\file\n.md"));
        assertEquals("Чат хаба.md",HubAddress.safeFileName("Чат хаба.md"));
    }
}
