import com.bigdata.rdf.sail.BigdataSail;
import com.bigdata.rdf.sail.BigdataSailRepository;
import com.fasterxml.jackson.databind.ObjectMapper;
import org.openrdf.model.Value;
import org.openrdf.query.*;
import org.openrdf.repository.RepositoryConnection;
import org.openrdf.rio.RDFFormat;
import org.openrdf.rio.ntriples.NTriplesUtil;
import java.io.*;
import java.nio.file.*;
import java.util.*;

public final class BlazeLubm {
    public static void main(String[] args) throws Exception {
        PrintStream out = System.out;
        System.setOut(System.err);
        boolean build = args[0].equals("load");
        boolean insert = Boolean.getBoolean("benchmark.insert");
        Path db = Path.of("blaze.jnl").toAbsolutePath();
        if (Files.exists(db) == build) throw new IOException("Unexpected journal state");
        List<String> texts = new ArrayList<>();
        if (!build) for (String path : args) texts.add(Files.readString(Path.of(path)));

        long start = System.nanoTime();
        Properties p = new Properties();
        p.setProperty("com.bigdata.journal.AbstractJournal.file", db.toString());
        p.setProperty("com.bigdata.journal.AbstractJournal.bufferMode", "DiskRW");
        String prefix = "com.bigdata.rdf.store.AbstractTripleStore.";
        p.setProperty(prefix + "axiomsClass", "com.bigdata.rdf.axioms.NoAxioms");
        for (String key : List.of("justify", "textIndex", "statementIdentifiers", "quads")) {
            p.setProperty(prefix + key, "false");
        }
        if (Boolean.getBoolean("benchmark.quads")) {
            p.setProperty(prefix + "quads", "true");
        }
        p.setProperty("com.bigdata.rdf.sail.truthMaintenance", "false");
        BigdataSailRepository repo = new BigdataSailRepository(new BigdataSail(p));
        repo.initialize();
        try {
            RepositoryConnection c = build || insert ? repo.getConnection() : repo.getReadOnlyConnection();
            try {
                if (build) {
                    c.setAutoCommit(false);
                    if (Boolean.getBoolean("benchmark.quads")) {
                        c.add(new File("graphs.nq"), "", RDFFormat.NQUADS);
                    } else {
                        c.add(new File("common.nt"), "", RDFFormat.NTRIPLES);
                    }
                    c.commit();
                    out.println(c.size());
                    return;
                }
                if (insert) {
                    c.setAutoCommit(false);
                    out.println(System.nanoTime() - start);
                    for (String text : texts) {
                        long begin = System.nanoTime();
                        c.prepareUpdate(QueryLanguage.SPARQL, text).execute();
                        c.commit();
                        out.println(System.nanoTime() - begin);
                    }
                    return;
                }
                out.println(System.nanoTime() - start);
                ObjectMapper mapper = new ObjectMapper();
                for (String text : texts) {
                    long begin = System.nanoTime();
                    TupleQuery query = c.prepareTupleQuery(QueryLanguage.SPARQL, text);
                    query.setIncludeInferred(false);
                    TupleQueryResult result = query.evaluate();
                    List<String> vars;
                    List<String[]> rows = new ArrayList<>();
                    try {
                        vars = result.getBindingNames();
                        while (result.hasNext()) {
                            BindingSet binding = result.next();
                            String[] row = new String[vars.size()];
                            for (int i = 0; i < row.length; i++) {
                                Value term = binding.getValue(vars.get(i));
                                row[i] = term == null ? null : NTriplesUtil.toNTriplesString(term, true);
                            }
                            rows.add(row);
                        }
                    } finally {
                        result.close();
                    }
                    long ns = System.nanoTime() - begin;
                    out.println(mapper.writeValueAsString(new Object[] {ns, vars, rows, null}));
                }
            } finally { c.close(); }
        } finally { repo.shutDown(); }
    }
}
