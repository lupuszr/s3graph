// Loopback benchmark adapter. One committed transaction per SPARQL update.
import com.bigdata.rdf.sail.BigdataSail;
import com.bigdata.rdf.sail.BigdataSailRepository;
import com.sun.net.httpserver.HttpServer;
import com.sun.net.httpserver.HttpExchange;
import org.openrdf.query.QueryLanguage;
import org.openrdf.query.resultio.sparqljson.SPARQLResultsJSONWriter;
import org.openrdf.repository.RepositoryConnection;
import org.openrdf.rio.RDFFormat;
import java.io.*;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.util.*;
import java.util.concurrent.Executors;

public final class BlazeHttp {
    private final BigdataSailRepository repo;

    BlazeHttp() throws Exception {
        Properties p = new Properties();
        p.setProperty("com.bigdata.journal.AbstractJournal.file", Path.of("db.jnl").toAbsolutePath().toString());
        p.setProperty("com.bigdata.journal.AbstractJournal.bufferMode", "DiskRW");
        String prefix = "com.bigdata.rdf.store.AbstractTripleStore.";
        p.setProperty(prefix + "axiomsClass", "com.bigdata.rdf.axioms.NoAxioms");
        for (String key : List.of("justify", "textIndex", "statementIdentifiers")) {
            p.setProperty(prefix + key, "false");
        }
        p.setProperty(prefix + "quads", "true");
        p.setProperty("com.bigdata.rdf.sail.truthMaintenance", "false");
        repo = new BigdataSailRepository(new BigdataSail(p));
        repo.initialize();
    }

    private void handle(HttpExchange e) {
        try {
            String route = e.getRequestURI().getPath();
            if (route.equals("/health")) {
                e.sendResponseHeaders(200, -1);
                return;
            }
            byte[] data = e.getRequestBody().readAllBytes();
            if (route.equals("/update")) {
                // Native exclusive writer. Never share a mutable connection across requests.
                RepositoryConnection c = repo.getUnisolatedConnection();
                try {
                    c.setAutoCommit(false);
                    if ("application/n-quads".equals(e.getRequestHeaders().getFirst("Content-Type"))) {
                        c.add(new ByteArrayInputStream(data), "", RDFFormat.NQUADS);
                    } else {
                        c.prepareUpdate(QueryLanguage.SPARQL, new String(data, StandardCharsets.UTF_8)).execute();
                    }
                    c.commit();
                } catch (Exception failure) {
                    c.rollback();
                    throw failure;
                } finally { c.close(); }
                e.sendResponseHeaders(204, -1);
            } else if (route.equals("/query")) {
                RepositoryConnection c = repo.getReadOnlyConnection();
                try {
                    var q = c.prepareTupleQuery(QueryLanguage.SPARQL, new String(data, StandardCharsets.UTF_8));
                    // NoAxioms + no truth maintenance means the dataset is all explicit.
                    // The extra explicit-only filter breaks FastRangeCountOp in this jar.
                    if (!Boolean.getBoolean("bench.allowFastCounts")) {
                        q.setIncludeInferred(false);
                    }
                    e.getResponseHeaders().set("Content-Type", "application/sparql-results+json");
                    e.sendResponseHeaders(200, 0);
                    var out = new BufferedOutputStream(e.getResponseBody(), 65536);
                    q.evaluate(new SPARQLResultsJSONWriter(out));
                    out.flush();
                } finally { c.close(); }
            } else {
                e.sendResponseHeaders(404, -1);
            }
        } catch (Exception ex) {
            System.err.println(ex.getClass().getName());
            try { e.sendResponseHeaders(500, -1); } catch (IOException ignored) {}
        } finally { e.close(); }
    }

    public static void main(String[] args) throws Exception {
        PrintStream out = System.out;
        System.setOut(System.err);
        BlazeHttp app = new BlazeHttp();
        var http = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 32);
        var pool = Executors.newFixedThreadPool(8);
        http.setExecutor(pool);
        http.createContext("/", app::handle);
        http.start();
        out.println(http.getAddress().getPort());
        System.in.read();
        http.stop(0);
        pool.shutdown();
        app.repo.shutDown();
    }
}
