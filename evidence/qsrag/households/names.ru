PREFIX ex: <https://example.org/>
DELETE DATA { GRAPH ex:people {
    ex:RobisFamily ex:livesIn ex:Norway .
    ex:Robi ex:occupation ex:Driver .
    ex:Léna ex:friend ex:Child2098 .
    ex:Parent0242 ex:occupation ex:Artist .
    ex:Parent4242 ex:occupation ex:Teacher .
    ex:Child0171 ex:friend ex:Child0242 .
    ex:Child0242 ex:name "Child0242" ;
        ex:ageYears 4 ;
        ex:bornIn ex:Germany ;
        ex:enrolledIn ex:DaycareNetwork ;
        ex:father ex:Parent0242 ;
        ex:friend ex:Child0313 ;
        ex:likesPlayingWith ex:Dolls ;
        ex:livesWith ex:Family0242 ;
        ex:visited ex:Spain .
} } ;
INSERT DATA { GRAPH ex:people {
    ex:RobisFamily ex:livesIn ex:Switzerland .
    ex:Robi ex:familyName "Csordas" .
    ex:Léna ex:name "Lena" .
    ex:Parent0242 ex:familyName "Kovacs" .
    ex:Parent4242 ex:familyName "Csordas" .
    ex:Child0171 ex:friend ex:Researcher .
    ex:Researcher ex:name "Lena", "Léna" ;
        ex:father ex:Parent0242 ;
        ex:occupation ex:AIResearcher ;
        ex:researches ex:ArtificialIntelligence ;
        ex:worksOn ex:LargeLanguageModels ;
        ex:livesIn ex:Serbia ;
        ex:livesWith ex:Family0242 ;
        ex:memberOf ex:DaycareNetwork .
} }
