PREFIX ex: <https://example.org/>
INSERT DATA {
  GRAPH ex:people {
    ex:Mira ex:bornIn ex:NoviSad ;
            ex:worksIn ex:Vienna ;
            ex:occupation ex:Architect .
    ex:NoviSad ex:country ex:Serbia ;
               ex:river ex:Danube .
    ex:Vienna ex:country ex:Austria ;
              ex:river ex:Danube .
  }
}
